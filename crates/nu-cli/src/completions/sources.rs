//! Compact built-in completion sources: flags, variables, environment variables, attributes,
//! static signature lists, module exports, and `$env.config` / `$env` documentation lookup.

use std::{collections::HashMap, sync::OnceLock};

use nu_config::ConfigFileKind;
use nu_protocol::{
    DeclId, ENV_VARIABLE_ID, IN_VARIABLE_ID, LAST_RESULT_VAR_NAME, LAST_VARIABLE_ID, ModuleId,
    NU_VARIABLE_ID, Record, Span, SuggestionKind, Type, Value,
    engine::{DEFAULT_OVERLAY_NAME, OverlayFrame, StateWorkingSet},
};
use nu_utils::NuCow;
use reedline::Suggestion;

use crate::completions::{
    Candidates, Context, Detail, SemanticSuggestion,
    completion_common::surround_remove,
    quote::{Quote, Spelling, quote},
    taking, to_reedline_span,
    usage::Used,
};

/// The field of a flag's suggestion that says what it takes, which the panel draws as a type.
const TAKES: &str = "takes";

struct ConfigDoc {
    text: String,
    example: String,
    order: usize,
}

/// Documentation for each `$env.*` setting/variable parsed once from `config nu/env --doc`.
fn config_docs_map() -> &'static HashMap<String, ConfigDoc> {
    static DOCS: OnceLock<HashMap<String, ConfigDoc>> = OnceLock::new();
    DOCS.get_or_init(|| {
        let mut docs = HashMap::new();
        for kind in [ConfigFileKind::Config, ConfigFileKind::Env] {
            let mut comments: Vec<&str> = Vec::new();
            let mut setting: Option<(&str, String, Vec<&str>)> = None;
            let mut finish = |setting: Option<(&str, String, Vec<&str>)>| {
                if let Some((path, text, code)) = setting {
                    let order = docs.len();
                    docs.entry(path.to_owned()).or_insert_with(|| ConfigDoc {
                        text,
                        example: code.join("\n"),
                        order,
                    });
                }
            };
            for line in kind.doc().lines().map(str::trim_end) {
                let trimmed = line.trim_start();
                if let Some(comment) = trimmed.strip_prefix('#') {
                    finish(setting.take());
                    comments.push(comment.strip_prefix(' ').unwrap_or(comment));
                    continue;
                }
                if trimmed.is_empty() {
                    finish(setting.take());
                } else if let Some((_, _, code)) = &mut setting {
                    code.push(line);
                    continue;
                } else if !comments.is_empty()
                    && let Some(path) = trimmed
                        .strip_prefix("$env.")
                        .and_then(|rest| rest.split([' ', '=']).next())
                        .filter(|p| !p.is_empty())
                {
                    setting = Some((path, comments.join("\n").trim().to_owned(), vec![line]));
                }
                comments.clear();
            }
            finish(setting);
        }
        docs
    })
}

/// The code `config nu/env --doc` sets the `$env.<path>` setting with.
pub(crate) fn config_example(path: &str) -> Option<&'static str> {
    Some(config_docs_map().get(path)?.example.as_str()).filter(|e| !e.is_empty())
}

/// The settings documented inside the record `$env.<path>`, in documentation order.
pub(crate) fn config_fields(path: &str) -> Vec<(&'static str, String)> {
    let mut fields: Vec<(&str, usize)> = Vec::new();
    for (documented, doc) in config_docs_map() {
        let Some(field) = documented
            .strip_prefix(path)
            .and_then(|r| r.strip_prefix('.'))
            .and_then(|r| r.split('.').next())
        else {
            continue;
        };
        match fields.iter_mut().find(|(name, _)| *name == field) {
            Some((_, order)) => *order = (*order).min(doc.order),
            None => fields.push((field, doc.order)),
        }
    }
    fields.sort_by_key(|(_, order)| *order);
    fields
        .into_iter()
        .map(|(field, _)| {
            (
                field,
                config_doc(&format!("{path}.{field}")).map_or_default(|(first, _)| first),
            )
        })
        .collect()
}

/// Synthesized Markdown documentation for a record-valued `$env.<path>` config section.
pub(crate) fn config_section_doc(path: &str) -> Option<String> {
    let path = path.strip_prefix("$env.").unwrap_or(path);
    let fields = config_fields(path);
    if fields.is_empty() {
        return None;
    }
    let blocks: Vec<String> = fields
        .into_iter()
        .map(|(field, summary)| {
            let child = format!("{path}.{field}");
            let mut lines = vec![format!("# $env.{child}")];
            if !summary.is_empty() {
                lines.push(summary);
            }
            if let Some((_, rest)) = config_doc(&child)
                && let Some(def) = rest
                    .lines()
                    .map(str::trim)
                    .find(|l| l.starts_with("Default:"))
            {
                lines.push(def.to_owned());
            }
            if let Some(example) = config_example(&child) {
                lines.push(example.to_owned());
            }
            lines.join("\n")
        })
        .collect();
    Some(blocks.join("\n\n"))
}

/// Resolve synthesized Markdown documentation for a `$env.config` section member whose cell-path
/// `Value::Record` preview has child `columns`.
pub(crate) fn config_section_for_member(name: &str, columns: &[&str]) -> Option<String> {
    if columns.is_empty() {
        return None;
    }
    let matches_fields = |candidate: &str| {
        let fields = config_fields(candidate);
        fields.len() == columns.len()
            && fields
                .iter()
                .zip(columns)
                .all(|((field, _), col)| field == col)
    };
    let direct = format!("config.{name}");
    if matches_fields(&direct) {
        return config_section_doc(&direct);
    }
    let needle = format!(".{name}.");
    config_docs_map().keys().find_map(|documented| {
        let pos = documented.find(&needle)?;
        let prefix = &documented[..pos + 1 + name.len()];
        matches_fields(prefix)
            .then(|| config_section_doc(prefix))
            .flatten()
    })
}

/// First line (summary) and remaining lines (details) for a `$env.<path>` setting or variable.
pub(crate) fn config_doc(path: &str) -> Option<(String, String)> {
    let doc = &config_docs_map().get(path)?.text;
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

fn item_at(
    value: String,
    description: Option<String>,
    span: reedline::Span,
    kind: SuggestionKind,
    append_whitespace: bool,
) -> SemanticSuggestion {
    SemanticSuggestion {
        suggestion: Suggestion {
            value,
            description,
            span,
            append_whitespace,
            ..Suggestion::default()
        },
        detail: Detail {
            kind: Some(kind),
            ..Detail::default()
        },
        ..Default::default()
    }
}

/// Active overlay frames in scope order (working-set delta innermost, then permanent state).
pub(crate) fn active_overlay_frames<'a>(
    working_set: &'a StateWorkingSet<'a>,
) -> Vec<&'a OverlayFrame> {
    let mut removed = Vec::new();
    let mut frames = Vec::new();
    for scope_frame in working_set.delta.scope.iter().rev() {
        frames.extend(scope_frame.active_overlays(&mut removed).rev());
    }
    frames.extend(working_set.permanent_state.active_overlays(&removed).rev());
    frames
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
        let mut item = item_at(
            name,
            description,
            span,
            SuggestionKind::Value(Type::String),
            true,
        );
        item.detail.help = help;
        candidates.push(item);
    }
    candidates
}

/// The overlays `overlay hide` can hide (active at runtime and in permanent state, except default).
pub(crate) fn overlays(ctx: &Context) -> Candidates {
    let mut prefix = ctx.prefix.to_vec();
    truncate_incomplete_escape(&mut prefix);
    if let Some(&q @ (b'\'' | b'"' | b'`')) = prefix.first() {
        let escaped = q == b'"'
            && prefix[..prefix.len() - 1]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count()
                % 2
                == 1;
        if prefix.len() == 1 || prefix.last() != Some(&q) || escaped {
            prefix.push(q);
        }
    }
    let (needle, error) = nu_parser::unescape_unquote_string(&prefix, ctx.span);
    let mut candidates = Candidates {
        needle: Some(needle),
        literal: true,
        ..Candidates::default()
    };
    if error.is_some() {
        return candidates;
    }
    let span = to_reedline_span(ctx.span, ctx.offset);
    let engine_state = ctx.working_set.permanent_state;
    for name in &ctx.stack.active_overlays {
        if name == DEFAULT_OVERLAY_NAME
            || !engine_state
                .active_overlay_names(&[])
                .any(|p| p == name.as_bytes())
        {
            continue;
        }
        let (value, display_override) = if name.starts_with('-') || nu_utils::needs_quoting(name) {
            (nu_utils::escape_quote_string(name), Some(name.clone()))
        } else {
            (name.clone(), None)
        };
        let mut item = item_at(value, None, span, SuggestionKind::Value(Type::String), true);
        item.suggestion.display_override = display_override;
        candidates.push_as(name.clone(), item);
    }
    candidates
}

fn truncate_incomplete_escape(prefix: &mut Vec<u8>) {
    if prefix.first() != Some(&b'"') {
        return;
    }
    let mut index = 1;
    while index < prefix.len() {
        if prefix[index] != b'\\' {
            index += 1;
            continue;
        }
        let incomplete = match &prefix[index + 1..] {
            [] | [b'u'] | [b'x'] => true,
            [b'x', digit] => digit.is_ascii_hexdigit(),
            [b'u', b'{', digits @ ..] => {
                digits.len() <= 6 && digits.iter().all(u8::is_ascii_hexdigit)
            }
            _ => false,
        };
        if incomplete {
            prefix.truncate(index);
            return;
        }
        index += 2;
    }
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
    let mut push = |v: &str| {
        candidates.push(item_at(
            v.to_owned(),
            None,
            span,
            SuggestionKind::Value(Type::String),
            taking::ends_an_argument(v, None),
        ));
    };
    match values {
        NuCow::Borrowed(vs) => vs.iter().for_each(|v| push(v)),
        NuCow::Owned(vs) => vs.iter().for_each(|v| push(v)),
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
        let long = named.long_name().map(|l| format!("--{l}"));
        let short = named.short.map(|s| format!("-{s}"));
        let (value, other) = match (long, short) {
            (Some(l), Some(s)) if short_typed && s.starts_with(typed.as_ref()) => (s, Some(l)),
            (Some(l), s) => (l, s),
            (None, Some(s)) => (s, None),
            (None, None) => continue,
        };
        let takes = named.arg.as_ref().and_then(crate::status_line::shape_label);
        let fields: Record = [("form", other), (TAKES, takes)]
            .into_iter()
            .filter_map(|(k, v)| Some((k.to_owned(), Value::string(v?, Span::unknown()))))
            .collect();
        let mut item = item_at(
            value,
            Some(named.desc.clone()),
            span,
            SuggestionKind::Flag,
            true,
        );
        item.detail.fields = (!fields.is_empty()).then_some(fields);
        candidates.push(item);
    }
    candidates
}

/// `attr` commands stripped of the leading `"attr "` prefix.
pub(crate) fn attributes(ctx: &Context) -> Candidates {
    let mut candidates = Candidates::default();
    let span = to_reedline_span(ctx.span, ctx.offset);
    for (decl_id, name, desc, ty) in ctx
        .working_set
        .find_commands_by_predicate(|s| s.starts_with(b"attr "), true)
    {
        let stripped = String::from_utf8_lossy(name.strip_prefix(b"attr ").unwrap_or(&name));
        candidates.push(item_at(
            stripped.into_owned(),
            desc,
            span,
            SuggestionKind::Command(ty, Some(decl_id)),
            false,
        ));
    }
    candidates
}

/// Definitions an attribute block may precede (`def`, `extern`, `export def`, `export extern`).
pub(crate) fn attributables(ctx: &Context) -> Candidates {
    let mut candidates = Candidates::default();
    let span = to_reedline_span(ctx.span, ctx.offset);
    for name in ["def", "extern", "export def", "export extern"] {
        if let Some(decl_id) = ctx.working_set.find_decl(name.as_bytes()) {
            let cmd = ctx.working_set.get_decl(decl_id);
            candidates.push(item_at(
                cmd.name().into(),
                Some(cmd.description().into()),
                span,
                SuggestionKind::Command(cmd.command_type(), Some(decl_id)),
                true,
            ));
        }
    }
    candidates
}

/// Variables visible in scope, plus `$nu`, `$env`, `$ans`, and (when input flows in) `$in`.
pub(crate) fn variables(ctx: &Context) -> Candidates {
    let (working_set, stack) = (ctx.working_set, ctx.stack);
    let mut candidates = Candidates::default();
    let span = to_reedline_span(ctx.span, ctx.offset);

    let mut vars = HashMap::from([
        ("$nu".into(), &NU_VARIABLE_ID),
        ("$env".into(), &ENV_VARIABLE_ID),
        (format!("${LAST_RESULT_VAR_NAME}"), &LAST_VARIABLE_ID),
    ]);
    if ctx.piped().is_some() || ctx.rows.is_some() || ctx.feed().is_some() {
        vars.insert("$in".into(), &IN_VARIABLE_ID);
    }
    for frame in active_overlay_frames(working_set) {
        for (name, var_id) in &frame.vars {
            if !stack.parent_deletions.contains(var_id) && !stack.deletions.contains(var_id) {
                vars.insert(String::from_utf8_lossy(name).into_owned(), var_id);
            }
        }
    }
    for (name, var_id) in vars {
        let ty = &working_set.get_variable(*var_id).ty;
        candidates.push(item_at(
            name,
            Some(ty.to_string()),
            span,
            SuggestionKind::Variable,
            !taking::has_members(ty),
        ));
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
    let spelling = Spelling {
        inside: Quote::opened_by(prefix.as_ref()),
        ..Spelling::default()
    };
    let mut push = |name: &str, desc: Option<String>, extra: Option<Vec<String>>, kind| {
        let mut item = item_at(quote(name, spelling).into_owned(), desc, span, kind, true);
        item.suggestion.extra = extra;
        candidates.push_as(name, item);
    };

    let working_set = module_set.unwrap_or(ctx.working_set);
    let module = working_set.get_module(module_id);
    for (name, decl_id) in &module.decls {
        let cmd = working_set.get_decl(*decl_id);
        push(
            &String::from_utf8_lossy(name),
            Some(cmd.description().to_string()),
            None,
            SuggestionKind::Command(cmd.command_type(), None),
        );
    }
    for (name, sub_id) in &module.submodules {
        let (desc, extra) = working_set
            .get_module_comments(*sub_id)
            .map(|spans| working_set.build_desc(spans))
            .unzip();
        push(
            &String::from_utf8_lossy(name),
            desc.or_else(|| Some("Submodule".into())),
            extra.map(|e| vec![e]),
            SuggestionKind::Module,
        );
    }
    for (name, var_id) in &module.constants {
        let desc = working_set
            .get_variable(*var_id)
            .const_val
            .as_ref()
            .and_then(|v| v.clone().coerce_into_string().ok());
        push(
            &String::from_utf8_lossy(name),
            desc,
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
    fn config_docs_examples_fields_and_sections_are_extracted() {
        let (first, rest) = config_doc("config.completions.quick").expect("documented");
        assert!(first.starts_with("Controls auto-selection") && rest.contains("Default: true"));
        assert!(config_doc("config.prompt.indicator").is_some());
        assert!(config_doc("config.no_such_setting").is_none());

        assert_eq!(
            config_example("config.completions.quick"),
            Some("$env.config.completions.quick = true")
        );
        assert_eq!(
            config_example("config.history.path"),
            Some("$env.config.history.path = \"~/custom/my-history.txt\"")
        );
        assert_eq!(config_example("config.no_such_setting"), None);

        let fields = config_fields("config.display_errors");
        assert_eq!(
            fields.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            ["exit_code", "termination_signal"]
        );
        assert!(fields.iter().all(|(_, first)| !first.is_empty()));
        assert_eq!(
            config_fields("config.history").first().map(|(n, _)| *n),
            Some("file_format")
        );
        assert!(config_fields("config.completions.quick").is_empty());

        let errors = config_section_doc("config.display_errors").expect("section doc");
        assert!(errors.contains("# $env.config.display_errors.exit_code"));
        assert!(errors.contains("Default: false"));
        assert!(errors.contains("# $env.config.display_errors.termination_signal"));
        assert!(
            config_section_doc("$env.config.history")
                .expect("history")
                .contains("# $env.config.history.file_format")
        );
        assert!(config_section_doc("config.completions.quick").is_none());
    }
}
