//! Completing the completion language while it is written: the sources after `@`, their columns
//! and the values to fix them to, the parent's flags in a route, and type names.

use super::{Candidates, Context, SemanticSuggestion, to_reedline_span};
use nu_parser::{BUILTIN_TYPE_NAMES, cursor::SpecPart, table_columns, table_named};
use nu_protocol::{
    BuiltinTable, SuggestionKind, SyntaxShape, TableRef, TypeAliasId, Value, engine::CommandType,
};
use reedline::Suggestion;

/// The builtin tables a source may name, as `@NAME` writes them.
const BUILTIN_TABLES: [BuiltinTable; 8] = [
    BuiltinTable::Hosts,
    BuiltinTable::Users,
    BuiltinTable::Groups,
    BuiltinTable::Signals,
    BuiltinTable::Processes,
    BuiltinTable::Env,
    BuiltinTable::Cwd,
    BuiltinTable::None,
];

/// The holes the language defines for text inside a word.
const BUILTIN_HOLES: [(&str, &str); 3] = [
    ("ws", "optional whitespace"),
    ("text", "characters up to the next literal that can follow"),
    ("quoted", "a quoted string"),
];

/// What `part` offers for the word `ctx` describes.
pub(crate) fn candidates(part: &SpecPart, ctx: &Context) -> Candidates {
    let mut offer = Offer::new(ctx);
    match part {
        SpecPart::CompleterSource if ctx.prefix.starts_with(b"$") => offer.constant_tables(),
        SpecPart::CompleterSource if ctx.prefix.is_empty() => {
            offer.sources();
            offer.constant_tables();
        }
        SpecPart::CompleterSource => offer.sources(),
        SpecPart::CompleterColumn { source } | SpecPart::CompleterFilterKey { source } => {
            offer.columns(source)
        }
        SpecPart::CompleterFilterValue { source, key } => offer.values(source, key),
        SpecPart::RouteFlag { parent } => offer.flags(parent),
        SpecPart::TypeName => offer.types(),
    }
    offer.candidates
}

/// The candidates being gathered for one word.
struct Offer<'c> {
    ctx: &'c Context<'c>,
    span: reedline::Span,
    candidates: Candidates,
}

impl<'c> Offer<'c> {
    fn new(ctx: &'c Context<'c>) -> Self {
        Self {
            ctx,
            span: to_reedline_span(ctx.span, ctx.offset),
            candidates: Candidates::default(),
        }
    }

    fn push(
        &mut self,
        value: impl Into<String>,
        description: Option<String>,
        kind: SuggestionKind,
    ) {
        self.candidates.push(SemanticSuggestion {
            suggestion: Suggestion {
                value: value.into(),
                description,
                span: self.span,
                append_whitespace: false,
                ..Suggestion::default()
            },
            kind: Some(kind),
            ..SemanticSuggestion::default()
        });
    }

    /// The commands that may provide rows, and the builtin tables.
    fn sources(&mut self) {
        let working_set = self.ctx.working_set;
        let providers = working_set.find_commands_by_predicate(|_| true, true);
        for (decl_id, name, description, ty) in providers {
            if ty == CommandType::Custom {
                let name = String::from_utf8_lossy(&name).into_owned();
                self.push(
                    name,
                    description,
                    SuggestionKind::Command(ty, Some(decl_id)),
                );
            }
        }
        for table in BUILTIN_TABLES {
            let description = Some(format!("builtin source: {}", builtin_description(table)));
            self.push(
                table.name(),
                description,
                SuggestionKind::Value(nu_protocol::Type::Table([].into())),
            );
        }
    }

    /// The `const` variables in scope that hold a table or a list, innermost scope first.
    fn constant_tables(&mut self) {
        let working_set = self.ctx.working_set;
        let mut removed_overlays = vec![];
        let mut frames = Vec::new();
        for scope_frame in working_set.delta.scope.iter().rev() {
            frames.extend(scope_frame.active_overlays(&mut removed_overlays).rev());
        }
        frames.extend(
            (working_set.permanent_state)
                .active_overlays(&removed_overlays)
                .rev(),
        );
        let mut seen = Vec::new();
        for (name, &var_id) in frames.into_iter().flat_map(|frame| &frame.vars) {
            let Some(value @ Value::List { .. }) = &working_set.get_variable(var_id).const_val
            else {
                continue;
            };
            // Shadowed or hidden by `unlet`: not this variable.
            if seen.contains(name) || working_set.find_variable(name) != Some(var_id) {
                continue;
            }
            seen.push(name.clone());
            let description = Some(value.get_type().to_string());
            let name = String::from_utf8_lossy(name).into_owned();
            self.push(name, description, SuggestionKind::Variable);
        }
    }

    /// The columns `source` is known to have.
    fn columns(&mut self, source: &str) {
        let working_set = self.ctx.working_set;
        let Some(table) = table_named(working_set, source) else {
            return;
        };
        for (column, ty) in table_columns(working_set, &table).unwrap_or_default() {
            self.push(column, Some(ty.to_string()), SuggestionKind::CellPath);
        }
    }

    /// The values the column `key` of a `const` table holds.
    fn values(&mut self, source: &str, key: &str) {
        let Some(TableRef::Const(value)) = table_named(self.ctx.working_set, source) else {
            return;
        };
        let Value::List { vals, .. } = *value else {
            return;
        };
        let mut seen: Vec<String> = Vec::new();
        for row in &vals {
            let Some(cell) = row.as_record().ok().and_then(|record| record.get(key)) else {
                continue;
            };
            let Ok(text) = cell.coerce_string() else {
                continue;
            };
            if !seen.contains(&text) {
                seen.push(text.clone());
                // A value that would end the word early is written quoted.
                let ends_word = |c: char| c.is_whitespace() || "()[],|\"'`".contains(c);
                let text = if text.is_empty() || text.contains(ends_word) {
                    nu_utils::escape_quote_string(&text)
                } else {
                    text
                };
                self.push(text, None, SuggestionKind::Value(cell.get_type()));
            }
        }
    }

    /// The flags of the extern `parent` (all its readings), which a section names.
    fn flags(&mut self, parent: &str) {
        let working_set = self.ctx.working_set;
        let Some(decl_id) = working_set.find_decl(parent.as_bytes()) else {
            return;
        };
        let decl = working_set.get_decl(decl_id);
        let Some(ext) = decl.as_extern() else {
            let signature = decl.signature();
            for flag in &signature.named {
                let description = Some(flag.desc.clone()).filter(|d| !d.is_empty());
                self.push(
                    format!("--{}", flag.long),
                    description,
                    SuggestionKind::Flag,
                );
            }
            return;
        };
        let mut seen: Vec<String> = Vec::new();
        for reading in &ext.readings {
            for element in &reading.elements {
                element.visit(&mut |element| {
                    if let nu_protocol::ElementKind::Flag(flag) = &element.kind {
                        for spelling in flag.spellings() {
                            if !seen.contains(&spelling) {
                                seen.push(spelling.clone());
                                let description =
                                    Some(element.description.clone()).filter(|d| !d.is_empty());
                                self.push(spelling, description, SuggestionKind::Flag);
                            }
                        }
                    }
                });
            }
        }
    }

    /// Nushell's types, the language's holes, and the type aliases in scope.
    fn types(&mut self) {
        for name in BUILTIN_TYPE_NAMES {
            let name = String::from_utf8_lossy(name).into_owned();
            self.push(
                name,
                Some("type".into()),
                SuggestionKind::Value(nu_protocol::Type::Any),
            );
        }
        for (name, description) in BUILTIN_HOLES {
            self.push(
                name,
                Some(description.into()),
                SuggestionKind::Value(nu_protocol::Type::String),
            );
        }
        let working_set = self.ctx.working_set;
        for id in 0..working_set.num_type_aliases() {
            let id = TypeAliasId::new(id);
            let alias = working_set.get_type_alias(id);
            if working_set.find_type_alias(alias.name.as_bytes()) == Some(id) {
                let description = match &alias.shape {
                    SyntaxShape::Sequence(_) => "sequence type",
                    _ => "type alias",
                };
                self.push(
                    alias.name.clone(),
                    Some(description.into()),
                    SuggestionKind::Value(nu_protocol::Type::Any),
                );
            }
        }
    }
}

/// What a builtin table offers.
fn builtin_description(table: BuiltinTable) -> &'static str {
    match table {
        BuiltinTable::Hosts => "known hosts",
        BuiltinTable::Users => "user names",
        BuiltinTable::Groups => "group names",
        BuiltinTable::Signals => "signal names",
        BuiltinTable::Processes => "process ids, described by their names",
        BuiltinTable::Env => "environment variable names",
        BuiltinTable::Cwd => "entries of the working directory",
        BuiltinTable::None => "nothing",
    }
}
