//! Completing the completion language while it is written: the sources after `@`, their columns
//! and the values to fix them to, the parent's flags in a route, and type names.

use super::{
    Candidates, Context, Detail, SemanticSuggestion, sources::active_overlay_frames,
    to_reedline_span,
};
use nu_parser::{BUILTIN_TYPE_NAMES, cursor::SpecPart, table_columns, table_named};
use nu_protocol::{
    BuiltinTable, ElementKind, SuggestionKind, SyntaxShape, TableRef, Type, TypeAliasId, Value,
    engine::CommandType,
};
use reedline::Suggestion;

const BUILTIN_TABLES: [(BuiltinTable, &str); 8] = [
    (BuiltinTable::Hosts, "known hosts"),
    (BuiltinTable::Users, "user names"),
    (BuiltinTable::Groups, "group names"),
    (BuiltinTable::Signals, "signal names"),
    (
        BuiltinTable::Processes,
        "process ids, described by their names",
    ),
    (BuiltinTable::Env, "environment variable names"),
    (BuiltinTable::Cwd, "entries of the working directory"),
    (BuiltinTable::None, "nothing"),
];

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
            detail: Detail {
                kind: Some(kind),
                ..Detail::default()
            },
            ..SemanticSuggestion::default()
        });
    }

    fn sources(&mut self) {
        for (decl_id, name, desc, ty) in self
            .ctx
            .working_set
            .find_commands_by_predicate(|_| true, true)
        {
            if ty == CommandType::Custom {
                self.push(
                    String::from_utf8_lossy(&name).into_owned(),
                    desc,
                    SuggestionKind::Command(ty, Some(decl_id)),
                );
            }
        }
        for (table, desc) in BUILTIN_TABLES {
            self.push(
                table.name(),
                Some(format!("builtin source: {desc}")),
                SuggestionKind::Value(Type::Table([].into())),
            );
        }
    }

    fn constant_tables(&mut self) {
        let working_set = self.ctx.working_set;
        let mut seen = Vec::new();
        for (name, &var_id) in active_overlay_frames(working_set)
            .into_iter()
            .flat_map(|f| &f.vars)
        {
            let Some(value @ Value::List { .. }) = &working_set.get_variable(var_id).const_val
            else {
                continue;
            };
            if !seen.contains(name) && working_set.find_variable(name) == Some(var_id) {
                seen.push(name.clone());
                self.push(
                    String::from_utf8_lossy(name).into_owned(),
                    Some(value.get_type().to_string()),
                    SuggestionKind::Variable,
                );
            }
        }
    }

    fn columns(&mut self, source: &str) {
        let ws = self.ctx.working_set;
        if let Some(table) = table_named(ws, source) {
            for (column, ty) in table_columns(ws, &table).unwrap_or_default() {
                self.push(column, Some(ty.to_string()), SuggestionKind::CellPath);
            }
        }
    }

    fn values(&mut self, source: &str, key: &str) {
        let Some(TableRef::Const(value)) = table_named(self.ctx.working_set, source) else {
            return;
        };
        let Value::List { vals, .. } = *value else {
            return;
        };
        let mut seen: Vec<String> = Vec::new();
        let ends_word = |c: char| c.is_whitespace() || "()[],|\"'`".contains(c);
        for row in &vals {
            let Some(cell) = row.as_record().ok().and_then(|r| r.get(key)) else {
                continue;
            };
            if let Ok(text) = cell.coerce_string()
                && !seen.contains(&text)
            {
                seen.push(text.clone());
                let written = if text.is_empty() || text.contains(ends_word) {
                    nu_utils::escape_quote_string(&text)
                } else {
                    text
                };
                self.push(written, None, SuggestionKind::Value(cell.get_type()));
            }
        }
    }

    fn flags(&mut self, parent: &str) {
        let ws = self.ctx.working_set;
        let Some(decl_id) = ws.find_decl(parent.as_bytes()) else {
            return;
        };
        let decl = ws.get_decl(decl_id);
        let Some(ext) = decl.as_extern() else {
            for flag in &decl.signature().named {
                self.push(
                    format!("--{}", flag.long),
                    Some(flag.desc.clone()).filter(|d| !d.is_empty()),
                    SuggestionKind::Flag,
                );
            }
            return;
        };
        let mut seen = Vec::new();
        for reading in &ext.readings {
            for element in &reading.elements {
                element.visit(&mut |el| {
                    if let ElementKind::Flag(flag) = &el.kind {
                        for spelling in flag.spellings() {
                            if !seen.contains(&spelling) {
                                seen.push(spelling.clone());
                                self.push(
                                    spelling,
                                    Some(el.description.clone()).filter(|d| !d.is_empty()),
                                    SuggestionKind::Flag,
                                );
                            }
                        }
                    }
                });
            }
        }
    }

    fn types(&mut self) {
        for name in BUILTIN_TYPE_NAMES {
            self.push(
                String::from_utf8_lossy(name).into_owned(),
                Some("type".into()),
                SuggestionKind::Value(Type::Any),
            );
        }
        for (name, desc) in BUILTIN_HOLES {
            self.push(name, Some(desc.into()), SuggestionKind::Value(Type::String));
        }
        let ws = self.ctx.working_set;
        for id in (0..ws.num_type_aliases()).map(TypeAliasId::new) {
            let alias = ws.get_type_alias(id);
            if ws.find_type_alias(alias.name.as_bytes()) == Some(id) {
                let desc = match &alias.shape {
                    SyntaxShape::Sequence(_) => "sequence type",
                    _ => "type alias",
                };
                self.push(
                    alias.name.clone(),
                    Some(desc.into()),
                    SuggestionKind::Value(Type::Any),
                );
            }
        }
    }
}
