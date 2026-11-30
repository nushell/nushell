//! Compact built-in completion sources: flags, variables, environment variables, attributes,
//! static signature lists, module exports, and `$env.config` / `$env` documentation lookup.

use std::{collections::HashMap, sync::OnceLock};

use nu_config::ConfigFileKind;
use nu_protocol::{
    DeclId, ENV_VARIABLE_ID, IN_VARIABLE_ID, LAST_RESULT_VAR_NAME, LAST_VARIABLE_ID, ModuleId,
    NU_VARIABLE_ID, Record, Span, SuggestionKind, Value, engine::StateWorkingSet,
};
use nu_utils::NuCow;
use reedline::Suggestion;

use crate::completions::{
    Candidates, Context, SemanticSuggestion,
    completion_common::surround_remove,
    quote::{Quote, Spelling, quote},
    taking, to_reedline_span,
    usage::Used,
};

/// The field of a flag's suggestion that says what it takes, which the panel draws as a type.
pub(crate) const TAKES: &str = "takes";

/// Documentation for each `$env.*` setting/variable parsed once from `config nu/env --doc`.
fn config_docs_map() -> &'static HashMap<String, String> {
    static DOCS: OnceLock<HashMap<String, String>> = OnceLock::new();
    DOCS.get_or_init(|| {
        let mut docs = HashMap::new();
        for kind in [ConfigFileKind::Config, ConfigFileKind::Env] {
            let mut comments: Vec<&str> = Vec::new();
            for line in kind.doc().lines().map(str::trim) {
                if let Some(comment) = line.strip_prefix('#') {
                    comments.push(comment.strip_prefix(' ').unwrap_or(comment));
                    continue;
                }
                let path = line
                    .strip_prefix("$env.")
                    .and_then(|rest| rest.split([' ', '=']).next())
                    .filter(|path| !path.is_empty());
                if let Some(path) = path
                    && !comments.is_empty()
                {
                    docs.entry(path.to_owned())
                        .or_insert_with(|| comments.join("\n").trim().to_owned());
                }
                comments.clear();
            }
        }
        docs
    })
}

/// First line (summary) and remaining lines (details) for a `$env.<path>` setting or variable.
pub(crate) fn config_doc(path: &str) -> Option<(String, String)> {
    let doc = config_docs_map().get(path)?;
    let (first, rest) = doc.split_once('\n').unwrap_or((doc, ""));
    let first = match first.split_once("): ") {
        Some((named, said))
            if named
                .split_once(" (")
                .is_some_and(|(name, _)| !name.contains(' ')) =>
        {
            said
        }
        _ => first,
    };
    Some((first.trim().to_owned(), rest.trim().to_owned()))
}

/// Environment variable names with `$env` doc summaries.
pub(crate) fn env_vars(ctx: &Context) -> Candidates {
    let mut candidates = Candidates::default();
    let span = to_reedline_span(ctx.span, ctx.offset);

    for name in ctx.stack.get_env_var_names(ctx.working_set.permanent_state) {
        let (description, help) = match config_doc(&name) {
            Some((first, rest)) => (
                Some(first),
                (!rest.is_empty()).then(|| Value::string(rest, Span::unknown())),
            ),
            None => (None, None),
        };
        candidates.push(SemanticSuggestion {
            suggestion: Suggestion {
                value: name,
                description,
                span,
                append_whitespace: true,
                ..Suggestion::default()
            },
            kind: Some(SuggestionKind::Value(nu_protocol::Type::String)),
            help,
            ..Default::default()
        });
    }
    candidates
}

/// Static value list declared on a command parameter.
pub(crate) fn list(
    values: &NuCow<&'static [&'static str], Vec<String>>,
    ctx: &Context,
) -> Candidates {
    let mut candidates = Candidates {
        used: Some(Used::Argument),
        ..Candidates::default()
    };
    let span = to_reedline_span(ctx.span, ctx.offset);
    let mut push = |value: &str| {
        candidates.push(SemanticSuggestion {
            suggestion: Suggestion {
                value: value.to_owned(),
                span,
                append_whitespace: taking::ends_an_argument(value, None),
                ..Suggestion::default()
            },
            kind: Some(SuggestionKind::Value(nu_protocol::Type::String)),
            ..Default::default()
        });
    };
    match values {
        NuCow::Borrowed(values) => values.iter().for_each(|v| push(v)),
        NuCow::Owned(values) => values.iter().for_each(|v| push(v)),
    }
    candidates
}

/// Named flags of `decl_id`, preferring short spelling when the user is typing `-x`.
pub(crate) fn flags(decl_id: DeclId, ctx: &Context) -> Candidates {
    let mut candidates = Candidates::default();
    let span = to_reedline_span(ctx.span, ctx.offset);
    let typed = ctx.prefix_str();
    let short_typed = typed.len() > 1 && typed.starts_with('-') && !typed.starts_with("--");

    for named in &ctx.working_set.get_decl(decl_id).signature().named {
        let long = named.long_name().map(|long| format!("--{long}"));
        let short = named.short.map(|short| format!("-{short}"));
        let (value, other) = match (long, short) {
            (Some(long), Some(short)) if short_typed && short.starts_with(typed.as_ref()) => {
                (short, Some(long))
            }
            (Some(long), short) => (long, short),
            (None, Some(short)) => (short, None),
            (None, None) => continue,
        };
        let takes = named.arg.as_ref().and_then(crate::status_line::shape_label);
        let fields: Record = [("form", other), (TAKES, takes)]
            .into_iter()
            .filter_map(|(k, v)| Some((k.to_owned(), Value::string(v?, Span::unknown()))))
            .collect();
        candidates.push(SemanticSuggestion {
            suggestion: Suggestion {
                value,
                description: Some(named.desc.clone()),
                span,
                append_whitespace: true,
                ..Suggestion::default()
            },
            kind: Some(SuggestionKind::Flag),
            fields: (!fields.is_empty()).then_some(fields),
            ..Default::default()
        });
    }
    candidates
}

/// `attr` commands stripped of the leading `"attr "` prefix.
pub(crate) fn attributes(ctx: &Context) -> Candidates {
    let mut candidates = Candidates::default();
    let span = to_reedline_span(ctx.span, ctx.offset);
    for (decl_id, name, description, ty) in ctx
        .working_set
        .find_commands_by_predicate(|s| s.starts_with(b"attr "), true)
    {
        let name = name.strip_prefix(b"attr ").unwrap_or(&name);
        candidates.push(SemanticSuggestion {
            suggestion: Suggestion {
                value: String::from_utf8_lossy(name).into_owned(),
                description,
                span,
                append_whitespace: false,
                ..Default::default()
            },
            kind: Some(SuggestionKind::Command(ty, Some(decl_id))),
            ..Default::default()
        });
    }
    candidates
}

/// Definitions an attribute block may precede (`def`, `extern`, `export def`, `export extern`).
pub(crate) fn attributables(ctx: &Context) -> Candidates {
    let working_set = ctx.working_set;
    let mut candidates = Candidates::default();
    let span = to_reedline_span(ctx.span, ctx.offset);
    for name in ["def", "extern", "export def", "export extern"] {
        let Some(decl_id) = working_set.find_decl(name.as_bytes()) else {
            continue;
        };
        let command = working_set.get_decl(decl_id);
        candidates.push(SemanticSuggestion {
            suggestion: Suggestion {
                value: command.name().into(),
                description: Some(command.description().into()),
                span,
                append_whitespace: true,
                ..Default::default()
            },
            kind: Some(SuggestionKind::Command(
                command.command_type(),
                Some(decl_id),
            )),
            ..Default::default()
        });
    }
    candidates
}

/// Variables visible in scope, plus `$nu`, `$env`, `$ans`, and (when input flows in) `$in`.
pub(crate) fn variables(ctx: &Context) -> Candidates {
    let working_set = ctx.working_set;
    let stack = ctx.stack;
    let mut candidates = Candidates::default();
    let current_span = to_reedline_span(ctx.span, ctx.offset);

    let mut vars = HashMap::new();
    vars.insert("$nu".into(), &NU_VARIABLE_ID);
    if ctx.piped.is_some() || ctx.rows.is_some() || ctx.feed.is_some() {
        vars.insert("$in".into(), &IN_VARIABLE_ID);
    }
    vars.insert("$env".into(), &ENV_VARIABLE_ID);
    vars.insert(format!("${LAST_RESULT_VAR_NAME}"), &LAST_VARIABLE_ID);

    let mut removed_overlays = vec![];
    for scope_frame in working_set.delta.scope.iter().rev() {
        for overlay_frame in scope_frame.active_overlays(&mut removed_overlays).rev() {
            for (name, var_id) in &overlay_frame.vars {
                if !stack.parent_deletions.contains(var_id) && !stack.deletions.contains(var_id) {
                    vars.insert(String::from_utf8_lossy(name).into_owned(), var_id);
                }
            }
        }
    }
    for overlay_frame in working_set
        .permanent_state
        .active_overlays(&removed_overlays)
        .rev()
    {
        for (name, var_id) in &overlay_frame.vars {
            if !stack.parent_deletions.contains(var_id) && !stack.deletions.contains(var_id) {
                vars.insert(String::from_utf8_lossy(name).into_owned(), var_id);
            }
        }
    }

    for (name, var_id) in vars {
        let ty = &working_set.get_variable(*var_id).ty;
        candidates.push(SemanticSuggestion {
            suggestion: Suggestion {
                value: name,
                span: current_span,
                description: Some(ty.to_string()),
                append_whitespace: !taking::has_members(ty),
                ..Suggestion::default()
            },
            kind: Some(SuggestionKind::Variable),
            ..Default::default()
        });
    }
    candidates
}

/// Commands, submodules, and constants exported by `module_id`.
pub(crate) fn exports(
    module_id: ModuleId,
    module_set: Option<&StateWorkingSet>,
    ctx: &Context,
) -> Candidates {
    let prefix = ctx.prefix_str();
    let mut candidates = Candidates {
        needle: Some(surround_remove(prefix.as_ref())),
        ..Candidates::default()
    };
    let span = to_reedline_span(ctx.span, ctx.offset);
    let inside = Quote::opened_by(prefix.as_ref());
    let mut push = |name: &str,
                    description: Option<String>,
                    extra: Option<Vec<String>>,
                    kind: SuggestionKind| {
        let value = quote(
            name,
            Spelling {
                inside,
                ..Spelling::default()
            },
        )
        .into_owned();
        candidates.push_as(
            name,
            SemanticSuggestion {
                suggestion: Suggestion {
                    value,
                    span,
                    description,
                    extra,
                    append_whitespace: true,
                    ..Suggestion::default()
                },
                kind: Some(kind),
                ..Default::default()
            },
        );
    };

    let working_set = module_set.unwrap_or(ctx.working_set);
    let module = working_set.get_module(module_id);

    for (name, decl_id) in &module.decls {
        let command = working_set.get_decl(*decl_id);
        push(
            &String::from_utf8_lossy(name),
            Some(command.description().to_string()),
            None,
            SuggestionKind::Command(command.command_type(), None),
        );
    }
    for (name, sub_id) in &module.submodules {
        let (description, extra) = working_set
            .get_module_comments(*sub_id)
            .map(|spans| working_set.build_desc(spans))
            .unzip();
        push(
            &String::from_utf8_lossy(name),
            description.or_else(|| Some("Submodule".into())),
            extra.map(|extra| vec![extra]),
            SuggestionKind::Module,
        );
    }
    for (name, var_id) in &module.constants {
        let variable = working_set.get_variable(*var_id);
        push(
            &String::from_utf8_lossy(name),
            variable
                .const_val
                .as_ref()
                .and_then(|value| value.clone().coerce_into_string().ok()),
            None,
            SuggestionKind::Variable,
        );
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_is_documented_by_the_comments_above_it() {
        let (first, rest) = config_doc("config.completions.quick").expect("documented");
        assert!(first.starts_with("Controls auto-selection"), "{first}");
        assert!(rest.contains("Default: true"), "{rest}");
        assert!(config_doc("config.prompt.indicator").is_some());
        assert!(config_doc("config.no_such_setting").is_none());
    }
}
