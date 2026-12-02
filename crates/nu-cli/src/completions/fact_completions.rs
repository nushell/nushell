//! Completions for the argument kinds a command declares with [`BuiltinCompletion`]:
//! the columns of the data piped into it, and running processes.
//!
//! [`BuiltinCompletion`]: nu_protocol::BuiltinCompletion

use crate::completions::{
    Completer, Context, Fetched, NuMatcher, SemanticSuggestion, to_reedline_span,
};
use nu_protocol::{SuggestionKind, Type};
use reedline::Suggestion;
use sysinfo::{ProcessesToUpdate, System};

/// The columns of a record, a table or a list of records.
fn columns(ty: &Type) -> Vec<(String, Type)> {
    match ty {
        Type::Record(cols) | Type::Table(cols) => cols.iter().cloned().collect(),
        Type::List(inner) => columns(inner),
        _ => Vec::new(),
    }
}

/// The columns of the data piped into the command (`ls | uniq-by <tab>`).
pub struct ColumnCompletion {
    pub input: Option<Type>,
}

impl Completer for ColumnCompletion {
    fn fetch(&mut self, ctx: &Context) -> Fetched {
        let Some(input) = &self.input else {
            return Fetched::default();
        };
        let found = columns(input);
        if found.is_empty() {
            // Unknown or untyped input: leave the slot to the shape-based fallback.
            return Fetched::default();
        }
        let span = to_reedline_span(ctx.span, ctx.offset);
        let mut matcher = NuMatcher::new(ctx.prefix_str(), ctx.options, true);
        for (name, ty) in found {
            matcher.add_semantic_suggestion(SemanticSuggestion {
                suggestion: Suggestion {
                    value: name,
                    description: Some(ty.to_string()),
                    span,
                    append_whitespace: true,
                    ..Suggestion::default()
                },
                kind: Some(SuggestionKind::CellPath),
            });
        }
        Fetched::answering(matcher.suggestion_results())
    }
}

/// Running processes by id, found by their name too (`kill <tab>`, `kill fire<tab>`).
pub struct ProcessCompletion;

impl Completer for ProcessCompletion {
    fn fetch(&mut self, ctx: &Context) -> Fetched {
        let prefix = ctx.prefix_str();
        let by_id = prefix.chars().all(|c| c.is_ascii_digit());
        let span = to_reedline_span(ctx.span, ctx.offset);
        let Ok(mut system) = System::new() else {
            return Fetched::default();
        };
        system.refresh_processes(ProcessesToUpdate::All, true);
        let mut matcher = NuMatcher::new(&prefix, ctx.options, true);
        let mut processes: Vec<_> = system.processes().iter().collect();
        processes.sort_by_key(|(pid, _)| **pid);
        for (pid, process) in processes {
            let id = pid.as_u32().to_string();
            let name = process.name().to_string_lossy().into_owned();
            let haystack = if by_id { id.clone() } else { name.clone() };
            matcher.add(
                haystack,
                SemanticSuggestion {
                    suggestion: Suggestion {
                        value: id,
                        description: Some(name),
                        span,
                        append_whitespace: true,
                        ..Suggestion::default()
                    },
                    kind: Some(SuggestionKind::Value(Type::Int)),
                },
            );
        }
        // The process table changes between prompts.
        Fetched::answering(matcher.suggestion_results()).without_cache()
    }
}
