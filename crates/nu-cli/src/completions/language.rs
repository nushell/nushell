//! Completing the completion language while it is written: the sources after `@`, their columns
//! and the values to fix them to, the parent's flags in a route, and type names.

use super::{
    Candidates, Context,
    quote::{Spelling, quote, would_misread},
    sources::{active_overlay_frames, flags},
};
use nu_parser::{BUILTIN_TYPE_NAMES, cursor::SpecPart, table_columns, table_named};
use nu_protocol::{
    BuiltinTable, ElementKind, SuggestionKind, SyntaxShape, TableRef, Type, TypeAliasId, Value,
    engine::CommandType,
};
use std::collections::HashSet;

const BUILTIN_TABLES: [(BuiltinTable, &str); 7] = [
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
        SpecPart::TypeName { of_word } => offer.types(*of_word),
    }
    offer.candidates
}

struct Offer<'c> {
    ctx: &'c Context<'c>,
    /// How what the user named is written where the cursor is.
    spelling: Spelling,
    candidates: Candidates,
}

impl<'c> Offer<'c> {
    fn new(ctx: &'c Context<'c>) -> Self {
        Self {
            ctx,
            spelling: Spelling::of_typed(&ctx.prefix_str()),
            candidates: Candidates::default(),
        }
    }

    /// Offers `text` as it is.
    fn push(&mut self, text: impl Into<String>, description: Option<String>, kind: SuggestionKind) {
        let item = self.ctx.offer(text, kind).described(description);
        self.candidates.push(item.ends_word(false));
    }

    /// Offers `text` written so that it is read back as it is, whatever it has in it.
    fn spell(&mut self, text: &str, description: Option<String>, kind: SuggestionKind) {
        let item = self.ctx.offer(quote(text, self.spelling), kind);
        let item = item.described(description).ends_word(false);
        self.candidates.push_as(text, item);
    }

    fn sources(&mut self) {
        for (decl_id, name, desc, ty) in self
            .ctx
            .working_set
            .find_commands_by_predicate(|_| true, true)
        {
            let name = String::from_utf8_lossy(&name);
            // `@` is followed by a name, and never by a string.
            if ty == CommandType::Custom && !would_misread(&name, true, false) {
                self.push(name, desc, SuggestionKind::Command(ty, Some(decl_id)));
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
        let table = table_named(ws, source.as_bytes());
        self.spelling.member = true;
        for (column, ty) in (table.and_then(|table| table_columns(ws, &table))).unwrap_or_default()
        {
            self.spell(&column, Some(ty.to_string()), SuggestionKind::CellPath);
        }
    }

    fn values(&mut self, source: &str, key: &str) {
        let Some(TableRef::Const(value)) = table_named(self.ctx.working_set, source.as_bytes())
        else {
            return;
        };
        let Value::List { vals, .. } = *value else {
            return;
        };
        let mut seen = HashSet::new();
        for row in &vals {
            // A column is fixed to a value that is something, so an empty one is not offered.
            if let Some(cell) = row.as_record().ok().and_then(|r| r.get(key))
                && let Ok(text) = cell.coerce_string()
                && !text.is_empty()
                && seen.insert(text.clone())
            {
                self.spell(&text, None, SuggestionKind::Value(cell.get_type()));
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
            self.candidates = flags(decl_id, self.ctx);
            for (_, item) in &mut self.candidates.items {
                item.suggestion.append_whitespace = false;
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
                                let desc = Some(el.description.clone());
                                self.push(spelling, desc, SuggestionKind::Flag);
                            }
                        }
                    }
                });
            }
        }
    }

    fn types(&mut self, of_word: bool) {
        for name in BUILTIN_TYPE_NAMES {
            self.push(
                String::from_utf8_lossy(name).into_owned(),
                Some("type".into()),
                SuggestionKind::Value(Type::Any),
            );
        }
        for (name, desc) in BUILTIN_HOLES.into_iter().filter(|_| of_word) {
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
