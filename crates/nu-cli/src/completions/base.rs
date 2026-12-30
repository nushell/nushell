use crate::completions::{
    ArgValueCompletion, Candidates, Context, Order,
    cell_path_completions::{cell_path, columns},
    command_completions::{CommandScope, commands},
    completer::{Operand, Terminal},
    completion_common::paths,
    custom_completions::UserCompletion,
    data::operands,
    dotnu_completions::{module_files, modules},
    operator_completions::operators,
    preview::cut,
    rank::Score,
    sources::{attributables, attributes, env_vars, exports, flags, list, overlays, variables},
    system::{self, System},
    trace::{Outcome, Role},
};
use nu_ansi_term::Style;
use nu_color_config::{NuStyle, get_shape_color};
use nu_protocol::{
    Config, DeclId, DynamicSuggestion, IntoValue, ModuleId, NuFile, Record, Span, SuggestionKind,
    Type, Value,
    ast::{Expression, FullCellPath},
    engine::{CommandType, StateWorkingSet},
};
use nu_utils::{NuCow, time::Instant};
use reedline::Suggestion;
use std::{borrow::Cow, sync::Arc};
use unicode_width::UnicodeWidthStr;

/// Where candidates come from, with what the source needs to know about the site.
pub(crate) enum Source<'a> {
    Nothing,
    Custom(UserCompletion),
    CommandWide(UserCompletion),
    Dynamic(ArgValueCompletion<'a>),
    Commands {
        scope: CommandScope,
        quoted: bool,
        parents: &'a [&'a str],
    },
    Subcommands {
        parent: &'a str,
        start: usize,
    },
    Paths {
        directories: bool,
    },
    /// The paths an external program's argument may name: the word as a whole, else, where it
    /// reads `--name=value` or `key=value` and the whole names nothing, its value (#10783).
    ExternalPaths,
    Modules(NuFile),
    ModuleFiles(NuFile),
    Variables,
    EnvVars,
    Overlays,
    System(System),
    Attributes,
    Attributables,
    Flags(DeclId),
    Operators(&'a Expression),
    Offered(Vec<SemanticSuggestion>),
    Connectors,
    Durations,
    CellPath {
        path: &'a FullCellPath,
        cursor: usize,
    },
    Columns,
    Operand(&'a Operand),
    Spec(&'a nu_parser::cursor::SpecPart),
    List(NuCow<&'static [&'static str], Vec<String>>),
    Exports {
        module: ModuleId,
        module_set: Option<Box<StateWorkingSet<'a>>>,
        at: Option<(Span, &'a [u8])>,
    },
}

pub(crate) const ENV_VAR_SOURCE: &str = "environment variable";

impl Source<'_> {
    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Self::Nothing => "",
            Self::Custom(user) | Self::CommandWide(user) => return user.source.clone(),
            Self::Dynamic(_) => "dynamic",
            Self::Commands { .. } | Self::Subcommands { .. } => "command",
            Self::Paths { directories: true } => "directory",
            Self::Paths { directories: false } | Self::ExternalPaths => "file",
            Self::Modules { .. } | Self::ModuleFiles { .. } => "module",
            Self::Variables => "variable",
            Self::EnvVars => ENV_VAR_SOURCE,
            Self::Overlays => "overlay",
            Self::System(kind) => kind.label(),
            Self::Attributes | Self::Attributables => "attribute",
            Self::Flags(_) => "flag",
            Self::Operators(_) => "operator",
            Self::Offered(_) => "offered",
            Self::Connectors => "connector",
            Self::Durations => "duration",
            Self::CellPath { .. } => "cell path",
            Self::Columns => "column",
            Self::Operand(_) => "value",
            Self::List(_) => "list",
            Self::Spec(_) => "completion language",
            Self::Exports { .. } => "module export",
        })
    }

    fn needs_terminal(&self) -> bool {
        matches!(self, Self::Custom(user) | Self::CommandWide(user) if user.is_interactive())
    }
}

fn candidates(source: &Source, ctx: &Context) -> Option<Candidates> {
    Some(match source {
        Source::Nothing => Candidates::default(),
        Source::Custom(user) => {
            return user
                .candidates(ctx)
                .map(|f| user.with_files_as_listed(f, ctx));
        }
        Source::CommandWide(user) => {
            return user
                .candidates(&Context {
                    prefix: b"",
                    ..*ctx
                })
                .map(|f| user.with_files_as_listed(f, ctx));
        }
        Source::Dynamic(slot) => return slot.dynamic(ctx),
        Source::Commands {
            scope,
            quoted,
            parents,
        } => commands(*scope, *quoted, parents, ctx),
        Source::Subcommands { parent, start } => {
            let path = ctx.token(Span::new(*start, ctx.span.end));
            let mut found = commands(CommandScope::InternalsOnly, false, &[*parent], &path);
            found.needle = Some(path.prefix_str().into_owned());
            found
        }
        Source::Paths { directories } => paths(ctx, *directories),
        Source::ExternalPaths => {
            let whole = paths(ctx, false);
            match ctx.assigned_value() {
                Some(value) if whole.items.is_empty() => paths(&value, false),
                _ => whole,
            }
        }
        Source::Modules(file) => modules(*file, ctx),
        Source::ModuleFiles(file) => module_files(*file, ctx),
        Source::Variables => variables(ctx),
        Source::EnvVars => env_vars(ctx),
        Source::Overlays => overlays(ctx),
        Source::System(kind) => system::candidates(*kind, ctx),
        Source::Attributes => attributes(ctx),
        Source::Attributables => attributables(ctx),
        Source::Flags(decl_id) => flags(*decl_id, ctx),
        Source::Operators(lhs) => operators(lhs, ctx),
        Source::Offered(items) => {
            let mut candidates = Candidates {
                order: Order::RankedThenGiven,
                typos: false,
                ..Candidates::default()
            };
            let span = to_reedline_span(ctx.span, ctx.offset);
            for mut item in items.iter().cloned() {
                item.suggestion.span = span;
                let name = item
                    .suggestion
                    .display_override
                    .clone()
                    .unwrap_or_else(|| item.suggestion.value.clone());
                candidates.push_as(name, item);
            }
            candidates
        }
        Source::Connectors => super::operator_completions::connectors(ctx),
        Source::Durations => super::data::durations(ctx),
        Source::CellPath { path, cursor } => cell_path(path, *cursor, ctx),
        Source::Columns => columns(ctx),
        Source::Operand(operand) => operands(operand, ctx),
        Source::List(values) => list(values, ctx),
        Source::Spec(part) => super::language::candidates(part, ctx),
        Source::Exports {
            module,
            module_set,
            at,
        } => {
            let item = at.map(|(span, prefix)| Context {
                span,
                prefix,
                ..*ctx
            });
            exports(*module, module_set.as_deref(), item.as_ref().unwrap_or(ctx))
        }
    })
}

/// Ask `sources` in turn, ranking what each offers up to the first that answers.
pub(crate) fn ask<'a>(
    sources: impl IntoIterator<Item = Source<'a>>,
    ctx: &Context,
) -> Vec<SemanticSuggestion> {
    ask_as(Role::Primary, sources, ctx).0
}

/// As [`ask`], the first of them asked as `first`, and whether the word is left open: every
/// source declined, or said that what comes after it may answer as well.
pub(crate) fn ask_as<'a>(
    first: Role,
    sources: impl IntoIterator<Item = Source<'a>>,
    ctx: &Context,
) -> (Vec<SemanticSuggestion>, bool) {
    let mut found = Vec::new();
    let mut sources = sources.into_iter();
    let mut role = first;
    let mut open = true;
    for source in sources.by_ref() {
        let traced = ctx.trace.as_ref().map(|trace| {
            trace.open(&source.label(), role);
            Instant::now()
        });
        role = Role::Fallback;
        let close = |outcome, cands, kept| {
            if let (Some(trace), Some(started)) = (&ctx.trace, traced) {
                trace.close(outcome, cands, kept, started.elapsed());
            }
        };

        // A source that asks the user is asked only by a question that has the terminal.
        if source.needs_terminal() && ctx.terminal == Terminal::Left {
            close(Outcome::NeedsTerminal, 0, 0);
            open = false;
            break;
        }
        let Some(offered) = candidates(&source, ctx) else {
            close(Outcome::Declined, 0, 0);
            continue;
        };
        let (partial, offered_count) = (offered.partial, offered.items.len());
        let label = source.label();
        let before = found.len();
        for mut suggestion in offered.suggestions(ctx) {
            suggestion
                .detail
                .source
                .get_or_insert_with(|| label.clone());
            let dup = found[..before].iter().any(|e: &SemanticSuggestion| {
                e.suggestion.value == suggestion.suggestion.value
                    && e.suggestion.span == suggestion.suggestion.span
            });
            if !dup {
                found.push(suggestion);
            }
        }
        close(Outcome::Answered, offered_count, found.len() - before);
        if !partial {
            open = false;
            break;
        }
    }
    if let Some(trace) = &ctx.trace {
        for source in sources {
            trace.skipped(&source.label(), Role::Fallback);
        }
    }
    (found, open)
}

pub(crate) fn to_reedline_span(span: Span, offset: usize) -> reedline::Span {
    reedline::Span::new(
        span.start.saturating_sub(offset),
        span.end.saturating_sub(offset),
    )
}

/// How far a suggestion can be trusted to describe things as they are now.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    #[default]
    Live,
    Cached,
    Derived,
}

/// What is shown of an offer beside its value: in the menu and the panel (as the
/// [`Suggestion::data`] of the offer), in `debug complete`, and by the language server.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Detail {
    pub kind: Option<SuggestionKind>,
    pub source: Option<Cow<'static, str>>,
    pub fields: Option<Record>,
    pub preview: Option<Value>,
    pub help: Option<Value>,
    pub help_at: Option<Arc<HelpAt>>,
    pub input: Option<Arc<str>>,
    /// The parameters still to write after a command offered in the middle of a line.
    pub usage: Option<String>,
    pub fixes: Option<String>,
    pub origin: Origin,
    pub section: Option<String>,
    pub group_title: Option<String>,
    pub blocked_by: Option<String>,
}

impl Detail {
    /// Whether the offer is a variable of the environment, whose kind is of what it holds.
    pub(crate) fn is_env_var(&self) -> bool {
        self.source.as_deref() == Some(ENV_VAR_SOURCE)
    }
}

/// The parameter of a command an offer is a value of, whose help is shown beside it. A word of
/// a program is in [`Slot::FlagName`]: it is a flag where it looks like one.
#[derive(Debug, PartialEq)]
pub struct HelpAt {
    pub command: DeclId,
    pub slot: Slot<String>,
}

pub use nu_protocol::ast::Slot;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SemanticSuggestion {
    pub suggestion: Suggestion,
    pub detail: Detail,
    pub score: Option<Score>,
    pub chose_spacing: bool,
    /// The offer is for a part of the line that was completed as a command line of its own:
    /// what a wrapper runs, or what a completer handed back.
    pub delegated: bool,
}

impl SemanticSuggestion {
    /// An offer of `value`, a `kind`, in place of `span`, that ends the word it is put in: a
    /// space follows it. [`Context::offer`] is one in place of the word that is completed.
    pub(crate) fn new(
        value: impl Into<String>,
        kind: SuggestionKind,
        span: reedline::Span,
    ) -> Self {
        Self {
            suggestion: Suggestion {
                value: value.into(),
                span,
                append_whitespace: true,
                ..Suggestion::default()
            },
            detail: Detail {
                kind: Some(kind),
                ..Detail::default()
            },
            ..Self::default()
        }
    }

    /// Said to be `description`. An empty one is kept, as `commandline complete --detailed` has
    /// always shown a command's.
    pub(crate) fn described(mut self, description: impl Into<Option<String>>) -> Self {
        self.suggestion.description = description.into();
        self
    }

    /// Shown as `name` where it is written another way.
    pub(crate) fn shown_as(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        self.suggestion.display_override = (name != self.suggestion.value).then_some(name);
        self
    }

    /// Whether it ends the word, or the word goes on after it.
    pub(crate) fn ends_word(mut self, ends: bool) -> Self {
        self.suggestion.append_whitespace = ends;
        self
    }

    /// The suggestion as reedline shows it, carrying its [`Detail`], with what a panel shows of
    /// it read from that detail once: its group, its detail columns written with `config`, why
    /// it is blocked, and the style of its kind in `kinds` where it has no style of its own.
    pub(crate) fn into_suggestion(self, kinds: &Kinds, config: &Config) -> Suggestion {
        let Self {
            suggestion, detail, ..
        } = self;
        Suggestion {
            group: detail.group_title.clone().filter(|title| !title.is_empty()),
            details: detail_columns(&suggestion, &detail, config),
            disabled: detail.blocked_by.clone(),
            style: suggestion.style.or_else(|| kinds.style_for(&detail)),
            ..suggestion
        }
        .with_data(detail)
    }

    pub fn from_dynamic_suggestion(
        suggestion: DynamicSuggestion,
        span: reedline::Span,
        style: Option<nu_ansi_term::Style>,
    ) -> Self {
        SemanticSuggestion {
            suggestion: Suggestion {
                value: suggestion.value,
                display_override: suggestion.display_override,
                description: suggestion.description,
                extra: suggestion.extra,
                append_whitespace: suggestion.append_whitespace,
                match_indices: suggestion.match_indices,
                style,
                span,
                ..Suggestion::default()
            },
            detail: Detail {
                kind: suggestion.kind,
                ..Detail::default()
            },
            ..Default::default()
        }
    }
}

const FIELD_COLUMNS: usize = 24;
const CACHED_MARK: &str = "↻";
const DERIVED_MARK: &str = "≈";

fn origin_mark(origin: Origin) -> Option<&'static str> {
    match origin {
        Origin::Live => None,
        Origin::Cached => Some(CACHED_MARK),
        Origin::Derived => Some(DERIVED_MARK),
    }
}

/// The shape a value of each type is painted as, as the highlighter paints its literal. Values of
/// other types are not painted.
const VALUE_SHAPES: [(Type, &str); 13] = [
    (Type::Int, "shape_int"),
    (Type::Number, "shape_int"),
    (Type::Float, "shape_float"),
    (Type::Bool, "shape_bool"),
    (Type::String, "shape_string"),
    (Type::Any, "shape_string"),
    (Type::Range, "shape_range"),
    (Type::Date, "shape_datetime"),
    (Type::Nothing, "shape_nothing"),
    (Type::Binary, "shape_binary"),
    (Type::Glob, "shape_globpattern"),
    (Type::Filesize, "filesize"),
    (Type::Duration, "duration"),
];

/// Syntax-highlight palette for completion items by [`SuggestionKind`], read from the config once.
#[derive(Clone, Copy)]
pub(crate) struct Kinds {
    command: Style,
    keyword: Style,
    external: Style,
    flag: Style,
    variable: Style,
    operator: Style,
    /// The style of a value of each type of [`VALUE_SHAPES`], in its order.
    values: [Style; VALUE_SHAPES.len()],
}

impl Kinds {
    /// The styles `config` gives the shapes each kind of offer is painted as.
    pub(crate) fn new(config: &Config) -> Self {
        let shape = |name: &str| get_shape_color(name, config);
        Self {
            command: shape("shape_internalcall"),
            keyword: shape("shape_keyword"),
            external: shape("shape_external"),
            flag: shape("shape_flag"),
            variable: shape("shape_variable"),
            operator: shape("shape_operator"),
            values: VALUE_SHAPES.map(|(_, name)| shape(name)),
        }
    }

    /// The style of the kind of offer `detail` is of, when offers of that kind are painted.
    fn style_for(&self, detail: &Detail) -> Option<Style> {
        Some(match detail.kind.as_ref()? {
            SuggestionKind::Command(CommandType::External, _) => self.external,
            SuggestionKind::Command(CommandType::Keyword, _) => self.keyword,
            SuggestionKind::Command(..) => self.command,
            SuggestionKind::Flag => self.flag,
            SuggestionKind::Variable => self.variable,
            SuggestionKind::Operator => self.operator,
            SuggestionKind::Value(_) if detail.is_env_var() => self.variable,
            SuggestionKind::Value(ty) => VALUE_SHAPES
                .iter()
                .zip(self.values)
                .find_map(|((of, _), style)| (of == ty).then_some(style))?,
            SuggestionKind::Directory
            | SuggestionKind::File
            | SuggestionKind::Module
            | SuggestionKind::CellPath => return None,
        })
    }
}

/// The dim columns right of a suggestion: what it fixes, or its type, or what it is an alias
/// for; then its extra fields, written with `config`; then a mark for a row that is not live.
fn detail_columns(suggestion: &Suggestion, detail: &Detail, config: &Config) -> Vec<String> {
    let mut cols = Vec::new();
    if let Some(fixed) = detail.fixes.as_deref().filter(|s| !s.is_empty()) {
        cols.push(cut(&format!("← {}", one_line(fixed)), FIELD_COLUMNS));
    } else if let Some(ty) = suggestion_type(suggestion, detail) {
        cols.push(ty);
    } else if let Some(alias) = subcommand_alias(suggestion) {
        cols.push(alias);
    }
    cols.extend(detail.fields.iter().flatten().filter_map(|(_, value)| {
        let clean = one_line(&value.to_expanded_string(", ", config));
        (!clean.is_empty()).then(|| cut(&clean, FIELD_COLUMNS))
    }));
    cols.extend(origin_mark(detail.origin).map(str::to_owned));
    cols
}

fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn suggestion_type(item: &Suggestion, detail: &Detail) -> Option<String> {
    if let Some(SuggestionKind::Value(ty)) = &detail.kind {
        return detail.is_env_var().then(|| ty.to_string());
    }
    let line = item.description.as_deref()?.lines().next()?.trim();
    let (ty, widest) = match detail.kind.as_ref()? {
        SuggestionKind::CellPath => (line.split(" · ").next()?.trim(), 16),
        SuggestionKind::Variable => (line, 24),
        _ => return None,
    };
    (!ty.is_empty() && ty.width() <= widest).then(|| ty.to_owned())
}

fn subcommand_alias(item: &Suggestion) -> Option<String> {
    let desc = item.description.as_deref()?.lines().next()?.trim();
    if let Some(target) = desc
        .strip_prefix("alias for ")
        .map(|r| r.trim_matches('`').trim())
        && !target.is_empty()
    {
        return Some(cut(&format!("→ {target}"), FIELD_COLUMNS));
    }
    let trimmed = one_line(item.extra.as_ref()?.first()?);
    (trimmed.starts_with("alias") && trimmed.width() <= FIELD_COLUMNS).then_some(trimmed)
}

impl IntoValue for SemanticSuggestion {
    fn into_value(self, span: Span) -> Value {
        let mut record = Record::new();
        record.insert("value", Value::string(self.suggestion.value, span));

        record.insert("span", span_record(self.suggestion.span, span));

        if let Some(display) = self.suggestion.display_override {
            record.insert("display_override", Value::string(display, span));
        }

        if let Some(style) = self.suggestion.style.map(NuStyle::from) {
            record.insert("style", style.into_value(span));
        }

        if let Some(description) = self.suggestion.description {
            record.insert("description", description.into_value(span));
        }

        if let Some(extra) = self.suggestion.extra {
            record.insert("extra", extra.into_value(span));
        }

        // Omit default fields to keep the common output compact.
        if self.suggestion.append_whitespace {
            record.insert("append_whitespace", Value::bool(true, span));
        }

        if let Some(match_indices) = self
            .suggestion
            .match_indices
            .filter(|indices| !indices.is_empty())
        {
            record.insert(
                "match_indices",
                Value::list(
                    match_indices
                        .into_iter()
                        .map(|index| Value::int(index as i64, span))
                        .collect(),
                    span,
                ),
            );
        }

        if let Some(kind) = self.detail.kind {
            let (kind_str, ty) = kind_name(&kind);
            record.insert("kind", kind_str.into_value(span));
            record.insert(
                "type",
                ty.map_or_else(|| Value::nothing(span), |ty| ty.into_value(span)),
            );
        }

        Value::record(record, span)
    }
}

pub(crate) fn kind_name(kind: &SuggestionKind) -> (&'static str, Option<String>) {
    match kind {
        SuggestionKind::Command(ty, _) => ("command", Some(ty.to_string())),
        SuggestionKind::Value(ty) => ("value", Some(ty.to_string())),
        SuggestionKind::CellPath => ("cell-path", None),
        SuggestionKind::Directory => ("directory", None),
        SuggestionKind::File => ("file", None),
        SuggestionKind::Flag => ("flag", None),
        SuggestionKind::Module => ("module", None),
        SuggestionKind::Operator => ("operator", None),
        SuggestionKind::Variable => ("variable", None),
    }
}

impl SemanticSuggestion {
    /// The record `debug complete` reports for a suggestion it shows.
    pub fn explain(&self, span: Span) -> Value {
        let text =
            |t: Option<&str>| t.map_or_else(|| Value::nothing(span), |s| Value::string(s, span));
        let (score, why) = match self.score {
            Some(s) => {
                let terms = [
                    ("matched", s.matched),
                    ("prefix", s.prefix),
                    ("exact", s.exact),
                    ("basename", s.basename),
                    ("hidden", s.hidden),
                    ("typo", s.typo),
                    ("used", s.used),
                    ("git", s.git),
                    ("fits", s.fits),
                ];
                let why = terms
                    .into_iter()
                    .filter(|(_, p)| *p != 0)
                    .map(|(k, p)| (k.to_owned(), Value::int(p.into(), span)))
                    .collect();
                (Value::int(s.total().into(), span), Value::record(why, span))
            }
            None => (Value::nothing(span), Value::nothing(span)),
        };
        Value::record(
            nu_protocol::record! {
                "value" => Value::string(&self.suggestion.value, span),
                "display" => Value::string(self.suggestion.display_value(), span),
                "description" => text(self.suggestion.description.as_deref()),
                "span" => span_record(self.suggestion.span, span),
                "append_whitespace" => Value::bool(self.suggestion.append_whitespace, span),
                "kind" => text(self.detail.kind.as_ref().map(|k| kind_name(k).0)),
                "score" => score,
                "why" => why,
                "source" => text(self.detail.source.as_deref()),
                "origin" => Value::string(match self.detail.origin {
                    Origin::Live => "live",
                    Origin::Cached => "cached",
                    Origin::Derived => "derived",
                }, span),
            },
            span,
        )
    }
}

/// A `{start, end}` record of the byte offsets of a part of the commandline.
pub(crate) fn span_record(span: reedline::Span, src_span: Span) -> Value {
    Value::record(
        nu_protocol::record! {
            "start" => Value::int(span.start as i64, src_span),
            "end" => Value::int(span.end as i64, src_span),
        },
        src_span,
    )
}

impl From<Suggestion> for SemanticSuggestion {
    fn from(suggestion: Suggestion) -> Self {
        Self {
            suggestion,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::completions::{CompletionEngine, Loaded};
    use nu_protocol::engine::{EngineState, Stack};

    fn offered(typed: &str, f: impl FnOnce(&Context) -> Vec<SemanticSuggestion>) -> Vec<String> {
        let engine_state = EngineState::new();
        let engine_state = Loaded::for_line(&engine_state, &Stack::new(), typed);
        let engine = CompletionEngine::new(&engine_state, &Stack::new());
        let working_set = StateWorkingSet::new(&engine_state);
        let request = engine.request(&working_set, typed, 0);
        let ctx = Context {
            prefix: typed.as_bytes(),
            ..request.context()
        };
        f(&ctx).into_iter().map(|s| s.suggestion.value).collect()
    }

    /// What a panel shows of an offer beside its value is read from its detail when it becomes
    /// a reedline suggestion: its group, its fields and origin, what it is an alias for, why it
    /// is blocked, and the style of its kind.
    #[test]
    fn into_suggestion_reads_what_a_panel_shows_from_the_detail() {
        let config = Config::default();
        let kinds = Kinds::new(&config);
        let offer = |value: &str, description: Option<&str>, detail: Detail| {
            SemanticSuggestion {
                suggestion: Suggestion {
                    value: value.into(),
                    description: description.map(Into::into),
                    ..Suggestion::default()
                },
                detail,
                ..SemanticSuggestion::default()
            }
            .into_suggestion(&kinds, &config)
        };

        let mut fields = Record::new();
        fields.push("updated", Value::test_string("2hr ago"));
        let branch = offer(
            "main",
            None,
            Detail {
                fields: Some(fields),
                origin: Origin::Cached,
                ..Detail::default()
            },
        );
        assert_eq!(branch.details, ["2hr ago", CACHED_MARK]);
        assert_eq!(branch.style, None);

        let alias = offer(
            "co",
            Some("alias for `checkout`"),
            Detail {
                kind: Some(SuggestionKind::Command(CommandType::External, None)),
                origin: Origin::Derived,
                ..Detail::default()
            },
        );
        assert_eq!(alias.details, ["→ checkout", DERIVED_MARK]);
        assert_eq!(
            alias.style,
            Some(get_shape_color("shape_external", &config))
        );

        let variable = offer(
            "ENV_CONVERSIONS",
            None,
            Detail {
                kind: Some(SuggestionKind::Value(Type::record())),
                source: Some(ENV_VAR_SOURCE.into()),
                ..Detail::default()
            },
        );
        assert_eq!(variable.details, ["record"]);

        let blocked = offer(
            "--yaml",
            None,
            Detail {
                kind: Some(SuggestionKind::Flag),
                group_title: Some("Output options".into()),
                blocked_by: Some("conflicts with --json".into()),
                ..Detail::default()
            },
        );
        assert_eq!(
            (blocked.group.as_deref(), blocked.disabled.as_deref()),
            (Some("Output options"), Some("conflicts with --json"))
        );
        assert!(blocked.data_ref::<Detail>().is_some());
    }

    fn named(value: &str) -> SemanticSuggestion {
        Suggestion {
            value: value.to_owned(),
            ..Suggestion::default()
        }
        .into()
    }

    #[test]
    fn candidates_match_by_text_keep_order_override_needle_and_chain_sources() {
        let found = offered("sr", |ctx| {
            let mut c = Candidates::default();
            c.push_as("src", named("'src dir'"));
            c.push_as("lib", named("'sr lib'"));
            c.suggestions(ctx)
        });
        assert_eq!(found, ["'src dir'"]);

        let kept = offered("a", |ctx| {
            let found = Candidates::kept(vec![named("b"), named("a")]).suggestions(ctx);
            assert!(found.iter().all(|f| f.score.is_none()));
            found
        });
        assert_eq!(kept, ["b", "a"]);

        let replaced = offered("ignored", |ctx| {
            let mut c = Candidates {
                needle: Some("fo".into()), // spellchecker:disable-line
                ..Candidates::default()
            };
            c.push(named("foo"));
            c.push(named("bar"));
            c.suggestions(ctx)
        });
        assert_eq!(replaced, ["foo"]);

        let std = || Source::Modules(NuFile::Module);
        assert_eq!(
            offered("", |ctx| ask([std(), Source::Nothing, std()], ctx)),
            ["std", "std-rfc"]
        );
        assert!(offered("", |ctx| ask([Source::Nothing, std()], ctx)).is_empty());
    }
}
