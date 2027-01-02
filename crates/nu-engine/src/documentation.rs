use crate::eval_ir_call;
use fancy_regex::{Captures, Regex};
use nu_protocol::{
    Alias, Category, Config, IntoPipelineData, Module, ModuleId, PipelineData, PositionalArg,
    Record, Signature, Span, SyntaxShape, Value,
    ast::{Call, Expr},
    engine::CommandType,
    engine::{Command, EngineState, Stack},
    ir, record,
};
use nu_utils::terminal_size;
use std::{
    borrow::Cow,
    collections::HashSet,
    fmt::Write,
    sync::{Arc, LazyLock},
};

/// ANSI style reset
const RESET: &str = "\x1b[0m";
/// ANSI set default color (as set in the terminal)
const DEFAULT_COLOR: &str = "\x1b[39m";
/// ANSI set default italic
const DEFAULT_ITALIC: &str = "\x1b[3;39m";
/// ANSI for snippets with invalid syntax when the `ansi` command isn't available: italic,
/// underlined and cyan, the default `shape_external` color
const DEFAULT_CODE_FALLBACK: &str = "\x1b[3;4;36m";

/// The style for code in backticks that isn't highlighted as Nushell: snippets with invalid
/// syntax, and words that parse as external commands or their arguments. It replaces faint
/// (SGR 2), which some terminals render nearly invisible.
///
/// The style is `attr` in the color of the theme's `shape_external`, which `help` also uses for
/// flag names. Only the color is taken: a color string, or a style record's `fg`. A record
/// without `fg` gives no color, so the code keeps the terminal's default color as flag names
/// do. Cyan, the default `shape_external` color, is used when `shape_external` isn't set.
fn code_fallback_style(config: &Config, attr: &str, head: Span) -> Value {
    let fg = match config.color_config.get("shape_external") {
        Some(Value::Record { val, .. }) => val.get("fg").cloned(),
        Some(color @ Value::String { .. }) => Some(color.clone()),
        _ => Some(Value::string("cyan", head)),
    };
    let mut style = Record::new();
    if let Some(fg) = fg {
        style.push("fg", fg);
    }
    style.push("attr", Value::string(attr, head));
    Value::record(style, head)
}

pub fn get_full_help(
    command: &dyn Command,
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
) -> String {
    get_full_help_inner(command, None, engine_state, stack, head)
}

/// Like [`get_full_help`], but uses `scope_name` as the display and subcommand-prefix name when
/// `command` is a module's `export def main` (which is defined as `main` but invoked under a
/// module-qualified name in scope).
pub fn get_full_help_for_name(
    command: &dyn Command,
    scope_name: &str,
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
) -> String {
    get_full_help_inner(command, Some(scope_name), engine_state, stack, head)
}

/// Returns the display/prefix name if `command` is a module's `export def main`.
///
/// Prefers `scope_name` when it is a non-empty, non-`"main"` name (such as `"outer inner"` for a
/// re-exported module). Otherwise looks up the name that the module's `main` currently has in
/// scope, and finally falls back to the exporting module's name. Treating `"main"` as absent
/// handles module-local aliases (`export alias go = main`) and hidden/shadowed `--help` fallbacks
/// that resolve to the bare declaration name.
pub fn module_main_display_name(
    command: &dyn Command,
    scope_name: Option<&str>,
    engine_state: &EngineState,
) -> Option<String> {
    let module = find_main_module(command, engine_state)?;
    let name = match scope_name {
        Some(name) if !name.is_empty() && name != "main" => name.to_owned(),
        _ => {
            let in_scope = module
                .main
                .and_then(|id| engine_state.find_decl_name(id, &[]));
            String::from_utf8_lossy(in_scope.unwrap_or(&module.name)).into_owned()
        }
    };
    Some(name)
}

fn find_main_module<'a>(
    command: &dyn Command,
    engine_state: &'a EngineState,
) -> Option<&'a Module> {
    // Search in reverse so a parent module that merged `export module mod { export def main ... }`
    // wins over its inner `mod`. Match by declaration identity rather than `command.name() == "main"`
    // so `export extern main` (whose signature is renamed to the module name) is covered too.
    (0..engine_state.num_modules())
        .rev()
        .map(|i| engine_state.get_module(ModuleId::new(i)))
        .find(|module| {
            module.main.is_some_and(|id| {
                let decl = engine_state.get_decl(id);
                std::ptr::addr_eq(decl, command) && decl.name() == command.name()
            })
        })
}

fn get_full_help_inner(
    command: &dyn Command,
    scope_name: Option<&str>,
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
) -> String {
    // Precautionary step to capture any command output generated during this operation. We
    // internally call several commands (`table`, `ansi`, `nu-highlight`) and get their
    // `PipelineData` using this `Stack`, any other output should not be redirected like the main
    // execution.
    let stack = &mut stack.start_collect_value();

    let nu_config = stack.get_config(engine_state);

    let mut sig = engine_state
        .get_signature(command)
        .update_from_command(command)
        .for_help(command.command_type());

    let module_main_name = module_main_display_name(command, scope_name, engine_state);
    let is_module_main = module_main_name.is_some();
    if let Some(name) = module_main_name {
        sig.name = name;
    }

    // Create ansi colors
    let mut help_style = HelpStyle::default();
    help_style.update_from_config(engine_state, &nu_config, head);

    let mut long_desc = String::new();

    let desc = &sig.description;
    if !desc.is_empty() {
        long_desc.push_str(&highlight_code(desc, engine_state, stack, head));
        long_desc.push_str("\n\n");
    }

    let extra_desc = &sig.extra_description;
    if !extra_desc.is_empty() {
        long_desc.push_str(&highlight_code(extra_desc, engine_state, stack, head));
        long_desc.push_str("\n\n");
    }

    match command.command_type() {
        CommandType::Alias => get_alias_documentation(
            &mut long_desc,
            command,
            &help_style,
            engine_state,
            stack,
            head,
        ),
        _ => get_command_documentation(
            &mut long_desc,
            command,
            &sig,
            is_module_main,
            &nu_config,
            &help_style,
            engine_state,
            stack,
            head,
        ),
    };

    let mut final_help = if !nu_config.use_ansi_coloring.get(engine_state) {
        nu_utils::strip_ansi_string_likely(long_desc)
    } else {
        long_desc
    };

    // Use the original declaration, not the alias's copy, when matching module parents.
    if let Some(alias) = command.as_alias()
        && alias.command.is_some()
        && let Expr::Call(call) = &alias.wrapped_call.expr
    {
        let target = engine_state.get_decl(call.decl_id);
        let resolved_name = String::from_utf8_lossy(&alias.resolved_name);
        let nested_help = get_full_help_inner(
            target,
            (!resolved_name.is_empty()).then_some(resolved_name.as_ref()),
            engine_state,
            stack,
            head,
        );
        if !nested_help.is_empty() {
            final_help.push_str("\n\n");
            final_help.push_str(&nested_help);
        }
    }

    final_help
}

/// Syntax highlight code using the `nu-highlight` command if available
fn try_nu_highlight(
    code_string: &str,
    reject_garbage: bool,
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
) -> Option<String> {
    let highlighter = engine_state.find_decl(b"nu-highlight", &[])?;

    let mut call = ir::Call::build(highlighter, head);
    if reject_garbage {
        call.add_flag(stack, "reject-garbage", "", head);
    }
    eval_ir_call(
        engine_state,
        stack,
        call,
        Value::string(code_string, head).into_pipeline_data(),
    )
    .and_then(|pipe| pipe.into_value(head))
    .and_then(|val| val.coerce_into_string())
    .ok()
}

/// Syntax highlight code using the `nu-highlight` command if available, falling back to the given string
pub fn nu_highlight_string(
    code_string: &str,
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
) -> String {
    try_nu_highlight(code_string, false, engine_state, stack, head)
        .unwrap_or_else(|| code_string.to_string())
}

/// Highlight a code snippet the way [`highlight_code`] highlights text between backticks
fn highlight_inline_code(
    content: &str,
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
) -> String {
    // Save current color config
    let config_old = stack.get_config(engine_state);
    let mut config = (*config_old).clone();

    // Style externals and external arguments with fallback style,
    // so nu-highlight styles code which is technically valid syntax,
    // but not an internal command is highlighted with the fallback style
    let code_style = code_fallback_style(&config, "u", head);
    let color_config = &mut config.color_config;
    color_config.insert("shape_external".into(), code_style.clone());
    color_config.insert("shape_external_resolved".into(), code_style.clone());
    color_config.insert("shape_externalarg".into(), code_style);
    // nu-highlight treats the end of the snippet as the cursor, so a snippet ending in a bracket
    // would get the matching-bracket underline, which reads as the fallback style here
    color_config.remove("shape_matching_brackets");

    // Apply config with external argument style
    stack.config = Some(Arc::new(config));

    // Highlight and reject invalid syntax
    let highlighted = try_nu_highlight(content, true, engine_state, stack, head)
        // // Make highlighted string italic
        .map(|text| {
            let resets = text.match_indices(RESET).count();
            // replace resets with reset + italic, so the whole string is italicized, excluding the final reset
            let text = text.replacen(
                RESET,
                &format!("{RESET}{DEFAULT_ITALIC}"),
                resets.saturating_sub(1),
            );
            // start italicized
            format!("{DEFAULT_ITALIC}{text}")
        });

    // Restore original config
    stack.config = Some(Arc::clone(&config_old));

    // Use fallback style if highlight failed/syntax was invalid
    highlighted.unwrap_or_else(|| {
        let style = code_fallback_style(&config_old, "iu", head);
        let ansi = ansi_for_color(engine_state, &config_old, &style, head)
            .unwrap_or_else(|| DEFAULT_CODE_FALLBACK.to_string());
        format!("{ansi}{content}{RESET}")
    })
}

/// Highlight code within backticks
///
/// Will attempt to use nu-highlight, falling back to the italic underlined
/// [`code_fallback_style`] on invalid syntax
fn highlight_code<'a>(
    text: &'a str,
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
) -> Cow<'a, str> {
    let config = stack.get_config(engine_state);
    if !config.use_ansi_coloring.get(engine_state) {
        return Cow::Borrowed(text);
    }

    // See [`tests::test_code_formatting`] for examples
    static PATTERN: &str = r"(?x)     # verbose mode
        (?<![\p{Letter}\d])    # negative look-behind for alphanumeric: ensure backticks are not directly preceded by letter/number.
        `
        ([^`\n]+?)           # capture characters inside backticks, excluding backticks and newlines. ungreedy.
        `
        (?![\p{Letter}\d])     # negative look-ahead for alphanumeric: ensure backticks are not directly followed by letter/number.
    ";
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(PATTERN).expect("valid regex"));

    let do_try_highlight = |captures: &Captures<'_, str>| match captures.get(1) {
        Some(content) => highlight_inline_code(content.as_str(), engine_state, stack, head),
        // this shouldn't happen
        None => String::new(),
    };
    RE.replace_all(text, do_try_highlight)
}

/// The source text an alias expands to, as written: `str trim` for `alias st = str trim`
fn alias_expansion<'a>(alias: &Alias, engine_state: &'a EngineState) -> Cow<'a, str> {
    String::from_utf8_lossy(engine_state.get_span_contents(alias.wrapped_call.span))
}

#[allow(clippy::too_many_arguments)]
fn get_alias_documentation(
    long_desc: &mut String,
    command: &dyn Command,
    help_style: &HelpStyle,
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
) {
    let help_section_name = &help_style.section_name;
    let help_subcolor_one = &help_style.subcolor_one;

    let alias_name = command.name();

    write!(
        long_desc,
        "{help_section_name}Alias{RESET}: {help_subcolor_one}{alias_name}{RESET}"
    )
    .expect("writing to a String is infallible");
    long_desc.push_str("\n\n");

    let Some(alias) = command.as_alias() else {
        // this is already checked in `help alias`, but just omit the expansion if this is somehow not actually an alias
        return;
    };

    write!(
        long_desc,
        "{help_section_name}Expansion{RESET}:\n  {}",
        nu_highlight_string(
            &alias_expansion(alias, engine_state),
            engine_state,
            stack,
            head
        )
    )
    .expect("writing to a String is infallible");
}

#[allow(clippy::too_many_arguments)]
fn get_command_documentation(
    long_desc: &mut String,
    command: &dyn Command,
    sig: &Signature,
    is_module_main: bool,
    nu_config: &Config,
    help_style: &HelpStyle,
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
) {
    let help_section_name = &help_style.section_name;
    let help_subcolor_one = &help_style.subcolor_one;

    let cmd_name = &sig.name;

    if !sig.search_terms.is_empty() {
        write!(
            long_desc,
            "{help_section_name}Search terms{RESET}: {help_subcolor_one}{}{RESET}\n\n",
            sig.search_terms.join(", "),
        )
        .expect("writing to a String is infallible");
    }

    write!(
        long_desc,
        "{help_section_name}Usage{RESET}:\n  > {}\n",
        sig.call_signature()
    )
    .expect("writing to a String is infallible");

    // TODO: improve the subcommand name resolution
    // issues:
    // - Subcommands are included violating module scoping
    //   - https://github.com/nushell/nushell/issues/11447
    let subcommand_prefix = format!("{cmd_name} ");
    // Boxed zero-sized builtins can share an address. Their names distinguish them.
    let is_parent = |id| {
        let decl = engine_state.get_decl(id);
        std::ptr::addr_eq(decl, command) && decl.name() == command.name()
    };
    let modules =
        || (0..engine_state.num_modules()).map(|i| engine_state.get_module(ModuleId::new(i)));
    let exports_parent = |module: &Module| {
        module.main.is_some_and(is_parent)
            || module
                .decls
                .get(cmd_name.as_bytes())
                .copied()
                .is_some_and(is_parent)
    };
    let module_exports_decl = |module: &Module, export_name: &[u8], decl_id| {
        module.decls.get(export_name) == Some(&decl_id)
            || (module.main.is_some_and(is_parent)
                && export_name
                    .strip_prefix(subcommand_prefix.as_bytes())
                    .is_some_and(|stripped| module.decls.get(stripped) == Some(&decl_id)))
    };
    let names_parent = |id, parent: &str| {
        if is_parent(id) {
            return true;
        }
        // A shortcut like `alias foo = first foo` must not bring another
        // module's bare children into the help for `first foo`.
        let Some(alias) = engine_state.get_decl(id).as_alias() else {
            return false;
        };
        let Expr::Call(call) = &alias.wrapped_call.expr else {
            return false;
        };
        is_parent(call.decl_id) && alias.resolved_name == parent.as_bytes()
    };

    // A local command keeps its bare namespace even when a saved alias is
    // the only way to reach it. Module exports can share that same bare name.
    let bare_parent = command.is_builtin()
        || engine_state
            .find_decl(cmd_name.as_bytes(), &[])
            .is_some_and(|id| names_parent(id, cmd_name))
        || !modules().any(exports_parent);

    // Visible children are callable under the current parent, independently of
    // which overlay introduced them. A saved parent also keeps its own children.
    let owns_child = |parent: &str, name: &[u8], child_id| {
        // An alias inside a module stores the bare head (`foo`), even when
        // invoked as `m foo`. Match both exports by identity in that case.
        let (direct, export_name) = if parent == cmd_name {
            (bare_parent, name)
        } else {
            let direct = engine_state
                .find_decl(parent.as_bytes(), &[])
                .is_some_and(|id| names_parent(id, parent));
            (direct, engine_state.get_decl(child_id).name().as_bytes())
        };
        direct
            || modules().any(|module| {
                exports_parent(module) && module_exports_decl(module, export_name, child_id)
            })
            || engine_state.active_overlays(&[]).rev().any(|layer| {
                layer.get_decl(name) == Some(child_id)
                    && layer
                        .get_decl(parent.as_bytes())
                        .is_some_and(|id| names_parent(id, parent))
            })
    };

    // A visible alias can outlive its target's registration. For a private
    // target, it is the alias itself that identifies the exporting module.
    let owns_target = |name: &str, call: &Call, alias: &Alias, alias_id| {
        let id = call.decl_id;
        let target = engine_state.get_decl(id);
        if (command.is_builtin() && target.is_builtin())
            || (bare_parent && engine_state.find_decl(name.as_bytes(), &[]) == Some(id))
        {
            return true;
        }
        let bare_call = alias.resolved_name == name.as_bytes();
        let target_span = target
            .decl_span()
            .or_else(|| engine_state.get_block(target.block_id()?).span);
        // A module may export an alias of a command from the enclosing scope.
        // Distinguish that from its own definitions and private imports.
        let local_to_module = |module: &Module| {
            module
                .span
                .zip(target_span)
                .is_some_and(|(scope, definition)| scope.contains_span(definition))
                || module.bare_imports.contains(&id)
        };
        let mut module_scoped = false;
        for module in modules() {
            let exports_alias = module.decls.get(alias.name.as_bytes()) == Some(&alias_id);
            let qualified_module_main_decl = module.main.is_some()
                && name
                    .as_bytes()
                    .strip_prefix(subcommand_prefix.as_bytes())
                    .is_some_and(|stripped| module.decls.get(stripped) == Some(&id));
            if exports_alias
                || module.decls.get(name.as_bytes()) == Some(&id)
                || qualified_module_main_decl
            {
                if exports_parent(module) {
                    return true;
                }
                module_scoped |= !bare_call
                    || qualified_module_main_decl
                    || (exports_alias && local_to_module(module));
            }
        }
        bare_parent && !module_scoped
    };
    // Every name in scope that lists a declaration as a subcommand, with the name to print and,
    // for an alias of a subcommand, the name of the subcommand it runs. A declaration can be
    // registered under several names (a script's `main bar` is also `script.nu bar`, #17719) and
    // only some of them may match, so every name is checked.
    let mut candidates: Vec<_> = engine_state
        .get_decls_sorted(false)
        .into_iter()
        .filter_map(|(overlay_name, decl_id)| {
            let decl = engine_state.get_decl(decl_id);
            let name = String::from_utf8_lossy(&overlay_name);

            // Prefer the overlay name for display. A module command registered as `spam foo bar`
            // can be shown as `foo bar` when `spam foo` is the command being documented.
            // An alias of a subcommand (`alias st = str trim` under `help str`) is
            // listed under the name it's called by, and `wraps` keeps the subcommand's name so the
            // alias sorts right after it. That name comes from the wrapped declaration, not from
            // the alias's signature, which is a copy taken before a script's `main bar` was
            // renamed to `script.nu bar`.
            let (name_to_print, wraps) = if name.starts_with(&subcommand_prefix)
                && owns_child(cmd_name, &overlay_name, decl_id)
            {
                (name.into_owned(), None)
            } else if !is_module_main
                && decl
                    .name()
                    .strip_prefix(&subcommand_prefix)
                    .and_then(|suffix| name.strip_suffix(suffix))
                    .and_then(|prefix| prefix.strip_suffix(' '))
                    .is_some_and(|parent| owns_child(parent, &overlay_name, decl_id))
            {
                (decl.name().to_owned(), None)
            } else {
                let alias = decl.as_alias()?;
                let Expr::Call(call) = &alias.wrapped_call.expr else {
                    return None;
                };
                // For a module's `main`, sibling commands have bare signature names (`two`),
                // whereas aliases targeting them via the module (`alias mt = my_command two`)
                // record the module-qualified `resolved_name`.
                let resolved_name = String::from_utf8_lossy(&alias.resolved_name);
                let wrapped = if is_module_main && resolved_name.starts_with(&subcommand_prefix) {
                    resolved_name.into_owned()
                } else {
                    engine_state
                        .get_signature(engine_state.get_decl(call.decl_id))
                        .name
                };
                if !wrapped.starts_with(&subcommand_prefix)
                    || !owns_target(&wrapped, call, alias, decl_id)
                {
                    return None;
                }
                (name.into_owned(), Some(wrapped))
            };

            // A hidden declaration can't be called, so it isn't listed. `find_decl` also rejects a
            // name that now resolves to another declaration.
            (engine_state.find_decl(&overlay_name, &[]) == Some(decl_id)).then_some((
                decl_id,
                name_to_print,
                wraps,
            ))
        })
        .collect();
    // A declaration that matches under one of its own names is listed under that name, not as an
    // alias of the subcommand it runs: a script's `alias "main baz" = main bar` is registered as
    // both `main baz` and `script.nu baz`, and is listed as `script.nu baz`. The sort is stable,
    // so within each group the names stay in alphabetical order and the first one wins.
    candidates.sort_by_key(|(_, _, wraps)| wraps.is_some());

    let mut subcommands = vec![];
    // Declarations already added to `subcommands`, so each one is listed once.
    let mut seen = HashSet::new();
    for (decl_id, name_to_print, wraps) in candidates {
        let decl = engine_state.get_decl(decl_id);

        // Don't display removed/deprecated commands in the Subcommands list.
        if !seen.insert(decl_id)
            || matches!(engine_state.get_signature(decl).category, Category::Removed)
        {
            continue;
        }

        let description = match decl.as_alias() {
            // Every alias shows what it runs. A doc comment on the alias replaces its default
            // "Alias for `...`" description, but the comment still shows in the alias's own help.
            // The expansion is joined onto one line to keep one entry per line, and highlighted
            // directly because it may contain backticks of its own.
            Some(alias) => {
                let expansion = alias_expansion(alias, engine_state)
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let expansion = if nu_config.use_ansi_coloring.get(engine_state) {
                    highlight_inline_code(&expansion, engine_state, stack, head)
                } else {
                    format!("`{expansion}`")
                };
                Cow::Owned(format!("Alias for {expansion}"))
            }
            None => highlight_code(decl.description(), engine_state, stack, head),
        };

        // If it's a plugin, alias, or custom command, display that information in the help
        let command_type = decl.command_type();
        let line = if command_type == CommandType::Plugin
            || command_type == CommandType::Alias
            || command_type == CommandType::Custom
        {
            format!(
                "  {help_subcolor_one}{name_to_print} {help_section_name}({command_type}){RESET} - {description}"
            )
        } else {
            format!("  {help_subcolor_one}{name_to_print}{RESET} - {description}")
        };

        // Sorted by name, except that an alias of a subcommand goes right after that subcommand.
        let (sort_name, after_wrapped) = match wraps {
            Some(wrapped) => (wrapped, true),
            None => (name_to_print, false),
        };
        subcommands.push((sort_name, after_wrapped, line));
    }

    if !subcommands.is_empty() {
        write!(long_desc, "\n{help_section_name}Subcommands{RESET}:\n")
            .expect("writing to a String is infallible");
        subcommands.sort();
        // `seen` lists each declaration once, but two declarations can still print the same line,
        // such as a top-level `foo bar` and a module's `foo bar` shown under its bare name.
        subcommands.dedup();
        for (_, _, line) in subcommands {
            long_desc.push_str(&line);
            long_desc.push('\n');
        }
    }

    if !sig.named.is_empty() {
        long_desc.push_str(&get_flags_section(sig, help_style, |v| match v {
            FormatterValue::DefaultValue(value) => nu_highlight_string(
                &value.to_parsable_string(", ", nu_config),
                engine_state,
                stack,
                head,
            ),
            FormatterValue::CodeString(text) => {
                highlight_code(text, engine_state, stack, head).to_string()
            }
        }))
    }

    write!(
        long_desc,
        "\n{help_section_name}Command Type{RESET}:\n  > {}\n",
        command.command_type()
    )
    .expect("writing to a String is infallible");

    if !sig.required_positional.is_empty()
        || !sig.optional_positional.is_empty()
        || sig.rest_positional.is_some()
    {
        write!(long_desc, "\n{help_section_name}Parameters{RESET}:\n")
            .expect("writing to a String is infallible");
        for positional in &sig.required_positional {
            write_positional(
                long_desc,
                positional,
                PositionalKind::Required,
                help_style,
                nu_config,
                engine_state,
                stack,
                head,
            );
        }
        for positional in &sig.optional_positional {
            write_positional(
                long_desc,
                positional,
                PositionalKind::Optional,
                help_style,
                nu_config,
                engine_state,
                stack,
                head,
            );
        }

        if let Some(rest_positional) = &sig.rest_positional {
            write_positional(
                long_desc,
                rest_positional,
                PositionalKind::Rest,
                help_style,
                nu_config,
                engine_state,
                stack,
                head,
            );
        }
    }

    fn get_term_width() -> usize {
        if let Ok((w, _h)) = terminal_size() {
            w as usize
        } else {
            80
        }
    }

    // Custom commands without explicit type annotations get a synthesized `any -> any` on their
    // block's signature for type-checking, while `command.signature()` keeps the declared types
    // (empty). Print that default on one line instead of a six-line table.
    if command.is_custom()
        && command.signature().input_output_types.is_empty()
        && let [(input, output)] = sig.input_output_types.as_slice()
    {
        writeln!(
            long_desc,
            "\n{help_section_name}Input/output types{RESET}: {input} -> {output}"
        )
        .expect("writing to a String is infallible");
    } else if !command.is_keyword()
        && !sig.input_output_types.is_empty()
        && let Some(decl_id) = engine_state.find_decl(b"table", &[])
    {
        let mut vals = vec![];
        for (input, output) in &sig.input_output_types {
            vals.push(Value::record(
                record! {
                    "input" => Value::string(input.to_string(), head),
                    "output" => Value::string(output.to_string(), head),
                },
                head,
            ));
        }

        let caller_stack = &mut Stack::new()
            .suppress_output()
            .suppress_stdin()
            .collect_value();
        let mut table_call = ir::Call::build(decl_id, head);
        // padding, see below
        let width = Value::int(get_term_width() as i64 - 2, head);
        table_call.add_named(caller_stack, "width", "", head, width);
        if let Ok(result) = eval_ir_call(
            engine_state,
            caller_stack,
            table_call,
            PipelineData::value(Value::list(vals, head), None),
        ) && let Ok((str, ..)) = result.collect_string_strict(head)
        {
            writeln!(long_desc, "\n{help_section_name}Input/output types{RESET}:")
                .expect("writing to a String is infallible");
            for line in str.lines() {
                writeln!(long_desc, "  {line}").expect("writing to a String is infallible");
            }
        }
    }

    let examples = command.examples();

    if !examples.is_empty() {
        write!(long_desc, "\n{help_section_name}Examples{RESET}:")
            .expect("writing to a String is infallible");
    }

    for example in examples {
        long_desc.push('\n');
        long_desc.push_str("  ");
        long_desc.push_str(&highlight_code(
            example.description,
            engine_state,
            stack,
            head,
        ));

        if !nu_config.use_ansi_coloring.get(engine_state) {
            write!(long_desc, "\n  > {}\n", example.example)
                .expect("writing to a String is infallible");
        } else {
            let code_string = nu_highlight_string(example.example, engine_state, stack, head);
            write!(long_desc, "\n  > {code_string}\n").expect("writing to a String is infallible");
        };

        if let Some(result) = &example.result {
            let table = engine_state.find_decl(b"table", &[]).and_then(|decl_id| {
                let mut table_call = ir::Call::build(decl_id, head);
                // collapse or expand the result
                let layout = if example.example.ends_with("--collapse") {
                    "collapse"
                } else {
                    "expand"
                };
                table_call.add_flag(stack, layout, "", head);
                let width = Value::int(get_term_width() as i64 - 2, head);
                table_call.add_named(stack, "width", "", head, width);
                eval_ir_call(
                    engine_state,
                    stack,
                    table_call,
                    PipelineData::value(dates_as_timestamps(result.clone()), None),
                )
                .ok()
            });

            for item in table.into_iter().flatten() {
                writeln!(
                    long_desc,
                    "  {}",
                    item.to_expanded_string("", nu_config)
                        .trim_end()
                        .trim_start_matches(|c: char| c.is_whitespace() && c != ' ')
                        .replace('\n', "\n  ")
                )
                .expect("writing to a String is infallible");
            }
        }
    }

    if long_desc.ends_with('\n') {
        long_desc.pop();
    }
}

/// `value` with every date, at any depth, replaced by its RFC 9557 text, so an example's result
/// shows the exact timestamp it holds and its time zone, if it has one. `table` shows dates in
/// lists and records as relative text ("2 years ago"), and a date on its own without its
/// fraction or zone.
fn dates_as_timestamps(mut value: Value) -> Value {
    let Ok(()) = value.recurse_mut::<std::convert::Infallible>(&mut |item| {
        if let Value::Date { val, .. } = item {
            *item = Value::string(val.to_rfc9557(), item.span());
        }
        Ok(())
    });
    value
}

fn update_ansi_from_config(
    ansi_code: &mut String,
    engine_state: &EngineState,
    nu_config: &Config,
    theme_component: &str,
    head: Span,
) {
    if let Some(ansi) = nu_config
        .color_config
        .get(theme_component)
        .and_then(|color| ansi_for_color(engine_state, nu_config, color, head))
    {
        *ansi_code = ansi;
    }
}

/// The ANSI escape for a configured color or style record, made by the `ansi` command
fn ansi_for_color(
    engine_state: &EngineState,
    nu_config: &Config,
    color: &Value,
    head: Span,
) -> Option<String> {
    let color = color_value_for_ansi(nu_config, color, head)?;
    let decl_id = engine_state.find_decl(b"ansi", &[])?;

    // Call ansi command using the color
    let caller_stack = &mut Stack::new()
        .suppress_output()
        .suppress_stdin()
        .collect_value();
    let mut ansi_call = ir::Call::build(decl_id, head);
    ansi_call.add_positional(caller_stack, head, color);
    let result = eval_ir_call(engine_state, caller_stack, ansi_call, PipelineData::empty()).ok()?;
    let (ansi, ..) = result.collect_string_strict(head).ok()?;
    Some(ansi)
}

/// The `ansi` argument for a configured color: a color name, or a style record with its values
/// as strings.
fn color_value_for_ansi(nu_config: &Config, color: &Value, span: Span) -> Option<Value> {
    match color {
        Value::Record { val, .. } => Some(Value::record(
            val.iter()
                .map(|(k, v)| {
                    let v = Value::string(v.to_expanded_string("", nu_config), span);
                    (k.clone(), v)
                })
                .collect(),
            span,
        )),
        Value::String { val, .. } => Some(Value::string(val.clone(), span)),
        _ => None,
    }
}

/// Contains the settings for ANSI colors in help output
///
/// By default contains a fixed set of (4-bit) colors
///
/// Can reflect configuration using [`HelpStyle::update_from_config`]
pub struct HelpStyle {
    section_name: String,
    subcolor_one: String,
    subcolor_two: String,
}

impl Default for HelpStyle {
    fn default() -> Self {
        HelpStyle {
            // default: green
            section_name: "\x1b[32m".to_string(),
            // default: cyan
            subcolor_one: "\x1b[36m".to_string(),
            // default: light blue
            subcolor_two: "\x1b[94m".to_string(),
        }
    }
}

impl HelpStyle {
    /// Pull colors from the [`Config`]
    ///
    /// Uses some arbitrary `shape_*` settings, assuming they are well visible in the terminal theme.
    ///
    /// Implementation detail: currently executes `ansi` command internally thus requiring the
    /// [`EngineState`] for execution.
    /// See <https://github.com/nushell/nushell/pull/10623> for details
    pub fn update_from_config(
        &mut self,
        engine_state: &EngineState,
        nu_config: &Config,
        head: Span,
    ) {
        update_ansi_from_config(
            &mut self.section_name,
            engine_state,
            nu_config,
            "shape_string",
            head,
        );
        update_ansi_from_config(
            &mut self.subcolor_one,
            engine_state,
            nu_config,
            "shape_external",
            head,
        );
        update_ansi_from_config(
            &mut self.subcolor_two,
            engine_state,
            nu_config,
            "shape_block",
            head,
        );
    }
}

#[derive(PartialEq)]
enum PositionalKind {
    Required,
    Optional,
    Rest,
}

#[allow(clippy::too_many_arguments)]
fn write_positional(
    long_desc: &mut String,
    positional: &PositionalArg,
    arg_kind: PositionalKind,
    help_style: &HelpStyle,
    nu_config: &Config,
    engine_state: &EngineState,
    stack: &mut Stack,
    head: Span,
) {
    let help_subcolor_one = &help_style.subcolor_one;
    let help_subcolor_two = &help_style.subcolor_two;

    // Indentation
    long_desc.push_str("  ");
    if arg_kind == PositionalKind::Rest {
        long_desc.push_str("...");
    }
    match &positional.shape {
        SyntaxShape::Keyword(kw, shape) => {
            write!(
                long_desc,
                "{help_subcolor_one}\"{}\" + {RESET}<{help_subcolor_two}{}{RESET}>",
                String::from_utf8_lossy(kw),
                shape,
            )
            .expect("writing to a String is infallible");
        }
        _ => {
            write!(
                long_desc,
                "{help_subcolor_one}{}{RESET} <{help_subcolor_two}{}{RESET}>",
                positional.name, positional.shape,
            )
            .expect("writing to a String is infallible");
        }
    };
    if !positional.desc.is_empty() || arg_kind == PositionalKind::Optional {
        write!(
            long_desc,
            ": {}",
            highlight_code(&positional.desc, engine_state, stack, head)
        )
        .expect("writing to a String is infallible");
    }
    if arg_kind == PositionalKind::Optional {
        if let Some(value) = &positional.default_value {
            write!(
                long_desc,
                " (optional, default: {})",
                nu_highlight_string(
                    &value.to_parsable_string(", ", nu_config),
                    engine_state,
                    stack,
                    head
                )
            )
            .expect("writing to a String is infallible");
        } else {
            long_desc.push_str(" (optional)");
        };
    }
    long_desc.push('\n');
}

/// Helper for `get_flags_section`
///
/// The formatter with access to nu-highlight must be passed to `get_flags_section`, but it's not possible
/// to pass separate closures since they both need `&mut Stack`, so this enum lets us differentiate between
/// default values to be formatted and strings which might contain code in backticks to be highlighted.
pub enum FormatterValue<'a> {
    /// Default value to be styled
    DefaultValue(&'a Value),
    /// String which might have code in backticks to be highlighted
    CodeString(&'a str),
}

fn write_flag_to_long_desc<F>(
    flag: &nu_protocol::Flag,
    long_desc: &mut String,
    help_subcolor_one: &str,
    help_subcolor_two: &str,
    formatter: &mut F,
) where
    F: FnMut(FormatterValue) -> String,
{
    // Indentation
    long_desc.push_str("  ");
    // Short flag shown before long flag
    if let Some(short) = flag.short {
        write!(long_desc, "{help_subcolor_one}-{short}{RESET}")
            .expect("writing to a String is infallible");
        if flag.long_name().is_some() {
            write!(long_desc, "{DEFAULT_COLOR},{RESET} ")
                .expect("writing to a String is infallible");
        }
    }
    if let Some(long) = flag.long_name() {
        write!(long_desc, "{help_subcolor_one}--{long}{RESET}")
            .expect("writing to a String is infallible");
    }
    if flag.required {
        long_desc.push_str(" (required parameter)")
    }
    // Type/Syntax shape info
    if let Some(arg) = &flag.arg {
        write!(long_desc, " <{help_subcolor_two}{arg}{RESET}>")
            .expect("writing to a String is infallible");
    }
    if !flag.desc.is_empty() {
        write!(
            long_desc,
            ": {}",
            formatter(FormatterValue::CodeString(&flag.desc))
        )
        .expect("writing to a String is infallible");
    }
    if let Some(value) = &flag.default_value {
        write!(
            long_desc,
            " (default: {})",
            formatter(FormatterValue::DefaultValue(value))
        )
        .expect("writing to a String is infallible");
    }
    long_desc.push('\n');
}

pub fn get_flags_section<F>(
    signature: &Signature,
    help_style: &HelpStyle,
    mut formatter: F, // format default Value or text with code (because some calls cannot access config or nu-highlight)
) -> String
where
    F: FnMut(FormatterValue) -> String,
{
    let help_section_name = &help_style.section_name;
    let help_subcolor_one = &help_style.subcolor_one;
    let help_subcolor_two = &help_style.subcolor_two;

    let mut long_desc = String::new();
    write!(long_desc, "\n{help_section_name}Flags{RESET}:\n")
        .expect("writing to a String is infallible");

    let help = signature.named.iter().find(|flag| flag.long == "help");
    let required = signature.named.iter().filter(|flag| flag.required);
    let optional = signature
        .named
        .iter()
        .filter(|flag| !flag.required && flag.long != "help");

    let flags = required.chain(help).chain(optional);

    for flag in flags {
        write_flag_to_long_desc(
            flag,
            &mut long_desc,
            help_subcolor_one,
            help_subcolor_two,
            &mut formatter,
        );
    }

    long_desc
}

#[cfg(test)]
mod tests {
    use nu_protocol::UseAnsiColoring;

    use super::*;

    #[test]
    fn test_code_formatting() {
        let mut engine_state = EngineState::new();
        let mut stack = Stack::new();

        // force coloring on for test
        let mut config = engine_state.get_config().as_ref().clone();
        config.use_ansi_coloring = UseAnsiColoring::True;
        engine_state.set_config(config);

        // using Cow::Owned here to mean a match, since the content changed,
        // and borrowed to mean not a match, since the content didn't change

        // match: typical example
        let haystack = "Run the `foo` command";
        assert!(matches!(
            highlight_code(haystack, &engine_state, &mut stack, Span::test_data()),
            Cow::Owned(_)
        ));

        // no match: backticks preceded by alphanum
        let haystack = "foo`bar`";
        assert!(matches!(
            highlight_code(haystack, &engine_state, &mut stack, Span::test_data()),
            Cow::Borrowed(_)
        ));

        // match: command at beginning of string is ok
        let haystack = "`my-command` is cool";
        assert!(matches!(
            highlight_code(haystack, &engine_state, &mut stack, Span::test_data()),
            Cow::Owned(_)
        ));

        // match: preceded and followed by newline is ok
        let haystack = "
        `command`
        ";
        assert!(matches!(
            highlight_code(haystack, &engine_state, &mut stack, Span::test_data()),
            Cow::Owned(_)
        ));

        // no match: newline between backticks
        let haystack = "// hello `beautiful \n world`";
        assert!(matches!(
            highlight_code(haystack, &engine_state, &mut stack, Span::test_data()),
            Cow::Borrowed(_)
        ));

        // match: backticks followed by period, not letter/number
        let haystack = "try running `my cool command`.";
        assert!(matches!(
            highlight_code(haystack, &engine_state, &mut stack, Span::test_data()),
            Cow::Owned(_)
        ));

        // match: backticks enclosed by parenthesis, not letter/number
        let haystack = "a command (`my cool command`).";
        assert!(matches!(
            highlight_code(haystack, &engine_state, &mut stack, Span::test_data()),
            Cow::Owned(_)
        ));

        // no match: only characters inside backticks are backticks
        // (the regex sees two backtick pairs with a single backtick inside, which doesn't qualify)
        let haystack = "```\ncode block\n```";
        assert!(matches!(
            highlight_code(haystack, &engine_state, &mut stack, Span::test_data()),
            Cow::Borrowed(_)
        ));
    }
}
