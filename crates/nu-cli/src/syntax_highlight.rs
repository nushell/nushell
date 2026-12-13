//! Syntax highlighting of the line being edited.
//!
//! A line is parsed once per edit ([`LineParseCache`]) and laid out once: the flattened shapes of
//! the parse are cut into [`Segment`]s that cover the line exactly, each naming the [`Slot`] whose
//! `$env.config.color_config` style paints it.

use crate::completions::on_demand::{OnDemand, Wait, with_modules};
use log::trace;
use nu_ansi_term::Style;
use nu_color_config::{get_matching_brackets_style, get_shape_color};
use nu_engine::env;
use nu_parser::{
    FlatShape, TokenContents, flatten_block_with_externs, lex, lex_with_delimiter_pairs, parse,
};
use nu_path::AbsolutePathBuf;
use nu_protocol::{
    AutoPair, AutoPairsConfig, Config, ParseError, Span,
    ast::{Block, Expr, Expression, PathMember, Traverse, Unit},
    engine::{EngineState, Stack, StateDelta, StateWorkingSet},
};
use nu_utils::time::Instant;
use reedline::{AbbrExpandContext, AutoPairAction, AutoPairContext, Highlighter, StyledText};
use std::{
    borrow::Cow,
    collections::HashMap,
    ffi::OsStr,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::Duration,
};

/// A highlighter that does nothing
///
/// Used to remove highlighting from a reedline instance
/// (letting NuHighlighter structs be dropped)
#[derive(Default)]
pub struct NoOpHighlighter {}

impl Highlighter for NoOpHighlighter {
    fn highlight(&self, _line: &str, _cursor: usize) -> reedline::StyledText {
        StyledText::new()
    }
}

const EXTERNAL_LIFETIME: Duration = Duration::from_secs(3);
const EXTERNALS_KEPT: usize = 256;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

macro_rules! define_slots {
    (
        shapes: [ $( $variant:ident $( ( $pat:pat ) )? => $key:literal ),* $(,)? ],
        extra: [ $( $extra:ident => $extra_key:literal ),* $(,)? ],
    ) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Slot { $( $variant, )* $( $extra, )* }

        impl Slot {
            const COUNT: usize = [ $( Self::$variant, )* $( Self::$extra, )* ].len();
            const ALL: [Slot; Self::COUNT] = [ $( Self::$variant, )* $( Self::$extra, )* ];

            fn of(shape: &FlatShape) -> Self {
                match shape {
                    $( FlatShape::$variant $( ( $pat ) )? => Self::$variant, )*
                    FlatShape::Subcommand => Self::External,
                }
            }

            fn key(self) -> &'static str {
                match self {
                    $( Self::$variant => $key, )*
                    $( Self::$extra => $extra_key, )*
                }
            }
        }
    };
}

define_slots! {
    shapes: [
        Binary => "shape_binary", Block => "shape_block", Bool => "shape_bool",
        Closure => "shape_closure", Custom(_) => "shape_custom", DateTime => "shape_datetime",
        Directory => "shape_directory", External(_) => "shape_external",
        ExternalArg => "shape_externalarg", ExternalResolved => "shape_external_resolved",
        Filepath => "shape_filepath", Flag => "shape_flag", Float => "shape_float",
        Garbage => "shape_garbage", GlobInterpolation => "shape_glob_interpolation",
        GlobPattern => "shape_globpattern", Int => "shape_int",
        InternalCall(_) => "shape_internalcall", Keyword => "shape_keyword",
        List => "shape_list", Literal => "shape_literal", MatchPattern => "shape_match_pattern",
        Nothing => "shape_nothing", Operator => "shape_operator", Pipe => "shape_pipe",
        Range => "shape_range", RawString => "shape_raw_string", Record => "shape_record",
        Redirection => "shape_redirection", Signature => "shape_signature",
        String => "shape_string", StringInterpolation => "shape_string_interpolation",
        Table => "shape_table", Variable(_) => "shape_variable", VarDecl(_) => "shape_vardecl",
    ],
    extra: [
        Filesize => "shape_filesize", Duration => "shape_duration",
        CellPath => "shape_cell_path", Type => "shape_type",
    ],
}

impl Slot {
    fn pending(text: &str) -> Option<Self> {
        Some(match text.chars().next()? {
            '$' => Self::Variable,
            '"' | '\'' | '`' => Self::String,
            '(' => Self::Block,
            '[' => Self::List,
            '{' => Self::Record,
            '+' | '-' | '*' | '/' | '=' | '<' | '>' | '!' | '%' | '^' | '&' | '|' | '~' => {
                Self::Operator
            }
            _ => return None,
        })
    }
}

struct ShapeStyles([Style; Slot::COUNT]);

impl ShapeStyles {
    fn of(config: &Config) -> Self {
        Self(Slot::ALL.map(|slot| get_shape_color(slot.key(), config)))
    }

    fn get(&self, slot: Slot) -> Style {
        self.0[slot as usize]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Gap,
    Slot(Slot),
    External(Span),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Segment {
    start: usize,
    end: usize,
    kind: Kind,
}

#[derive(Default)]
struct Refinements(Vec<(Span, Slot)>);

impl Refinements {
    fn of(working_set: &StateWorkingSet, block: &Block) -> Self {
        let mut found = Vec::new();
        block.flat_map(working_set, &Self::refine, &mut found);
        found.sort_unstable_by_key(|(span, _)| *span);
        Self(found)
    }

    fn refine(expression: &Expression) -> Vec<(Span, Slot)> {
        let member = |m: &PathMember| match m {
            PathMember::String { span, .. } | PathMember::Int { span, .. } => {
                (*span, Slot::CellPath)
            }
        };
        match &expression.expr {
            Expr::ValueWithUnit(value) => {
                let slot = match value.unit.item {
                    Unit::Filesize(_) => Slot::Filesize,
                    _ => Slot::Duration,
                };
                vec![(value.expr.span, slot), (value.unit.span, slot)]
            }
            Expr::Range(range) => std::iter::once(range.operator.span)
                .chain(range.next.as_ref().map(|_| range.operator.next_op_span))
                .map(|span| (span, Slot::Range))
                .collect(),
            Expr::FullCellPath(path) => path.tail.iter().map(member).collect(),
            Expr::CellPath(path) => path.members.iter().map(member).collect(),
            _ => Vec::new(),
        }
    }

    fn get(&self, span: Span) -> Option<Slot> {
        let at = self.0.binary_search_by_key(&span, |(s, _)| *s).ok()?;
        Some(self.0[at].1)
    }
}

struct Layout {
    segments: Vec<Segment>,
    pairs: Vec<(usize, usize)>,
}

impl Layout {
    fn new(
        line: &str,
        shapes: &[(Span, FlatShape)],
        refinements: &Refinements,
        declared_brackets: &[(usize, usize)],
        offset: usize,
    ) -> Self {
        let snap = |at: usize| (at..=line.len()).find(|&at| line.is_char_boundary(at));
        let mut cut: Vec<Segment> = Vec::with_capacity(shapes.len() * 2 + 1);
        let mut laid = 0;
        for (raw, shape) in shapes {
            let (span, kind) = match shape {
                FlatShape::External(alias) => (**alias, Kind::External(*raw)),
                _ => (
                    *raw,
                    Kind::Slot(refinements.get(*raw).unwrap_or_else(|| Slot::of(shape))),
                ),
            };
            let Some(start) = span.start.checked_sub(offset).and_then(snap) else {
                continue;
            };
            let Some(end) = snap(span.end.saturating_sub(offset).min(line.len())) else {
                continue;
            };
            if end <= laid {
                if let Some(last) = cut.last_mut()
                    && (last.start, last.end) == (start, end)
                    && last.kind == Kind::Slot(Slot::String)
                {
                    last.kind = kind;
                }
                continue;
            }
            let start = start.max(laid);
            if start >= end {
                continue;
            }
            if start > laid {
                cut.push(Segment {
                    start: laid,
                    end: start,
                    kind: Kind::Gap,
                });
            }
            cut.push(Segment { start, end, kind });
            laid = end;
        }
        if laid < line.len() {
            cut.push(Segment {
                start: laid,
                end: line.len(),
                kind: Kind::Gap,
            });
        }

        let mut segments = Vec::with_capacity(cut.len());
        let mut brackets = Vec::new();
        for segment in cut {
            match segment.kind {
                Kind::Slot(Slot::Signature) => {
                    lex_signature(line, segment, &mut segments, &mut brackets);
                }
                Kind::Gap
                | Kind::Slot(
                    Slot::List
                    | Slot::Table
                    | Slot::Record
                    | Slot::Block
                    | Slot::Closure
                    | Slot::MatchPattern,
                ) => {
                    scan_brackets(line, segment.start, segment.end, &mut brackets);
                    segments.push(segment);
                }
                _ => segments.push(segment),
            }
        }
        let mut pairs = pair_up(&brackets);
        pairs.extend(
            declared_brackets
                .iter()
                .filter_map(|&(o, c)| Some((o.checked_sub(offset)?, c.checked_sub(offset)?)))
                .filter(|&(o, c)| line.is_char_boundary(o) && line.is_char_boundary(c))
                .flat_map(|(o, c)| [(o, c), (c, o)]),
        );
        pairs.sort_unstable();
        pairs.dedup_by_key(|(at, _)| *at);
        Self { segments, pairs }
    }

    fn matching(&self, line: &str, cursor: usize) -> Option<[usize; 2]> {
        let on = (cursor < line.len()).then_some(cursor);
        let before = line[..cursor]
            .chars()
            .next_back()
            .map(|c| cursor - c.len_utf8());
        [on, before].into_iter().flatten().find_map(|at| {
            let found = self
                .pairs
                .binary_search_by_key(&at, |(open, _)| *open)
                .ok()?;
            let other = self.pairs[found].1;
            Some([at.min(other), at.max(other)])
        })
    }
}

fn scan_brackets(line: &str, start: usize, end: usize, out: &mut Vec<(usize, u8)>) {
    let bytes = line.as_bytes();
    let mut at = start;
    while at < end {
        match bytes[at] {
            b'#' if at == 0 || bytes[at - 1].is_ascii_whitespace() => {
                at = line[at..end].find('\n').map_or(end, |nl| at + nl);
                continue;
            }
            byte @ (b'{' | b'}' | b'[' | b']' | b'(' | b')') => out.push((at, byte)),
            _ => {}
        }
        at += 1;
    }
}

fn pair_up(brackets: &[(usize, u8)]) -> Vec<(usize, usize)> {
    let (mut open, mut pairs) = (Vec::new(), Vec::new());
    for &(at, byte) in brackets {
        let opens = match byte {
            b'}' => b'{',
            b']' => b'[',
            b')' => b'(',
            _ => {
                open.push((at, byte));
                continue;
            }
        };
        if let Some(&(opened, kind)) = open.last()
            && kind == opens
        {
            open.pop();
            pairs.extend([(opened, at), (at, opened)]);
        }
    }
    pairs.sort_unstable();
    pairs
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    Name,
    Type,
    Value,
}

fn ends_word(c: char) -> bool {
    c.is_whitespace() || matches!(c, ',' | ':' | '=' | '?' | '<' | '>' | '(' | ')' | '[' | ']')
}

fn lex_signature(
    line: &str,
    whole: Segment,
    out: &mut Vec<Segment>,
    brackets: &mut Vec<(usize, u8)>,
) {
    let text = &line[whole.start..whole.end];
    let bytes = text.as_bytes();
    let (mut at, mut angles, mut next) = (0, 0usize, Next::Name);
    while at < text.len() {
        let rest = &text[at..];
        let byte = bytes[at];
        let (len, kind) = match byte {
            b'#' if at == 0 || bytes[at - 1].is_ascii_whitespace() => {
                (rest.find('\n').unwrap_or(rest.len()), Kind::Gap)
            }
            b'[' | b']' | b'(' | b')' => {
                brackets.push((whole.start + at, byte));
                (1, Kind::Slot(Slot::Signature))
            }
            b'"' | b'\'' | b'`' => {
                let mut chars = rest.char_indices().skip(1);
                let mut len = rest.len();
                while let Some((index, c)) = chars.next() {
                    if byte == b'"' && c == '\\' {
                        chars.next();
                    } else if c as u32 == u32::from(byte) {
                        len = index + 1;
                        break;
                    }
                }
                next = Next::Name;
                (len, Kind::Slot(Slot::String))
            }
            b'-' if rest.starts_with("->") => {
                next = Next::Type;
                (2, Kind::Slot(Slot::Operator))
            }
            b'-' if next != Next::Value
                && rest[1..].starts_with(|c: char| c == '-' || c.is_alphanumeric()) =>
            {
                let dashes = rest.len() - rest.trim_start_matches('-').len();
                let name = rest[dashes..]
                    .find(ends_word)
                    .unwrap_or(rest.len() - dashes);
                (dashes + name, Kind::Slot(Slot::Flag))
            }
            b'.' if rest.starts_with("...") => (3, Kind::Slot(Slot::Operator)),
            b':' => {
                next = Next::Type;
                (1, Kind::Slot(Slot::Signature))
            }
            b'=' => {
                next = Next::Value;
                (1, Kind::Slot(Slot::Operator))
            }
            b'<' => {
                angles += 1;
                (1, Kind::Slot(Slot::Operator))
            }
            b'>' => {
                angles = angles.saturating_sub(1);
                if angles == 0 {
                    next = Next::Name;
                }
                (1, Kind::Slot(Slot::Operator))
            }
            b',' if angles > 0 => (1, Kind::Slot(Slot::Operator)),
            b',' => {
                next = Next::Name;
                (1, Kind::Slot(Slot::Signature))
            }
            b'?' => (1, Kind::Slot(Slot::Operator)),
            _ if byte.is_ascii_whitespace() => (
                rest.len() - rest.trim_start().len(),
                Kind::Slot(Slot::Signature),
            ),
            _ => {
                let len = rest
                    .find(ends_word)
                    .filter(|&len| len > 0)
                    .unwrap_or_else(|| rest.chars().next().map_or(1, char::len_utf8));
                let named = rest[len..].trim_start_matches([' ', '\t']).starts_with(':');
                let slot = match next {
                    Next::Value => {
                        next = Next::Name;
                        value_slot(&rest[..len])
                    }
                    Next::Type if !named => {
                        if angles == 0 && !rest[len..].starts_with('<') {
                            next = Next::Name;
                        }
                        Slot::Type
                    }
                    Next::Name if angles > 0 && !named => Slot::Type,
                    _ => Slot::Signature,
                };
                (len, Kind::Slot(slot))
            }
        };
        let len = len.max(1);
        out.push(Segment {
            start: whole.start + at,
            end: whole.start + at + len,
            kind,
        });
        at += len;
    }
}

fn value_slot(word: &str) -> Slot {
    match word {
        "true" | "false" => Slot::Bool,
        "null" => Slot::Nothing,
        _ if word.starts_with('$') => Slot::Variable,
        _ if word.parse::<i64>().is_ok() => Slot::Int,
        _ if word.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.')
            && word.parse::<f64>().is_ok() =>
        {
            Slot::Float
        }
        _ if word.starts_with(|c: char| c.is_ascii_digit()) => Slot::Int,
        _ => Slot::Signature,
    }
}

/// Engine bits that change span / block IDs. Overlay or file loads must miss the cache.
#[derive(Clone, Copy, PartialEq, Eq)]
struct HighlightEngineKey {
    span_start: usize,
    num_blocks: usize,
    num_decls: usize,
}

impl HighlightEngineKey {
    fn of(engine_state: &EngineState) -> Self {
        Self {
            span_start: engine_state.next_span_start(),
            num_blocks: engine_state.num_blocks(),
            num_decls: engine_state.num_decls(),
        }
    }
}

/// Parse/flatten result reused across paints of the same line.
#[derive(Clone)]
pub(crate) struct ParsedHighlight {
    pub(crate) block: Arc<Block>,
    pub(crate) delta: Arc<StateDelta>,
    pub(crate) errors: Arc<[ParseError]>,
    pub(crate) skipped_module_load: bool,
    shapes: Arc<Vec<(Span, FlatShape)>>,
    layout: Arc<Layout>,
    pub(crate) global_span_offset: usize,
}

impl ParsedHighlight {
    pub(crate) fn working_set<'a>(&self, engine_state: &'a EngineState) -> StateWorkingSet<'a> {
        let mut working_set = StateWorkingSet::new(engine_state);
        working_set.delta = StateDelta::clone(&self.delta);
        working_set
    }
}

struct HighlightCache {
    line: String,
    engine: HighlightEngineKey,
    parsed: ParsedHighlight,
}

/// What the highlighter worked out about the line being edited, kept for the next edit: its last
/// parse, the styles it painted with and which programs its words name. Shared by the
/// highlighter, the status line and the completer, so a keystroke parses the line once and looks
/// a program up on the `PATH` once.
#[derive(Clone, Default)]
pub(crate) struct LineParseCache(Arc<Kept>);

#[derive(Default)]
struct Kept {
    parsed: Mutex<Option<HighlightCache>>,
    styles: Mutex<Option<(Arc<Config>, Arc<ShapeStyles>)>>,
    externals: Mutex<ResolvedExternals>,
}

impl LineParseCache {
    pub(crate) fn parsed(&self, engine_state: &EngineState, line: &str) -> ParsedHighlight {
        let engine = HighlightEngineKey::of(engine_state);
        if let Some(cache) = lock(&self.0.parsed).as_ref()
            && cache.line == line
            && cache.engine == engine
        {
            return cache.parsed.clone();
        }

        let parsed = parse_highlight_line(engine_state, line);
        *lock(&self.0.parsed) = Some(HighlightCache {
            line: line.to_string(),
            engine,
            parsed: parsed.clone(),
        });
        parsed
    }

    fn styles(&self, config: &Arc<Config>) -> Arc<ShapeStyles> {
        let mut kept = lock(&self.0.styles);
        match kept.as_ref() {
            Some((seen, styles)) if Arc::ptr_eq(seen, config) => Arc::clone(styles),
            _ => {
                let styles = Arc::new(ShapeStyles::of(config));
                *kept = Some((Arc::clone(config), Arc::clone(&styles)));
                styles
            }
        }
    }

    /// Whether the word at `raw_span` names a program on the `PATH` of `stack`, as it was found
    /// within the last [`EXTERNAL_LIFETIME`] in the same directory and with the same `PATH`.
    pub(crate) fn external_is_resolved(
        &self,
        engine_state: &EngineState,
        stack: &Stack,
        line: &str,
        global_span_offset: usize,
        raw_span: Span,
        paths: Option<&str>,
    ) -> bool {
        let word = span_text(line, global_span_offset, engine_state, raw_span).into_owned();
        let surroundings = (engine_state.cwd(Some(stack)).ok(), paths.map(str::to_owned));
        {
            let mut kept = lock(&self.0.externals);
            if kept.surroundings.as_ref() != Some(&surroundings) {
                kept.seen.clear();
                kept.surroundings = Some(surroundings);
            }
            if let Some(&(at, resolved)) = kept.seen.get(&word)
                && at.elapsed() < EXTERNAL_LIFETIME
            {
                return resolved;
            }
        }
        let resolved = resolves_on_path(
            engine_state,
            stack,
            line,
            global_span_offset,
            raw_span,
            paths,
        );
        let mut kept = lock(&self.0.externals);
        if kept.seen.len() >= EXTERNALS_KEPT {
            kept.seen.clear();
        }
        kept.seen.insert(word, (Instant::now(), resolved));
        resolved
    }
}

#[cfg(test)]
impl LineParseCache {
    pub(crate) fn holds(&self, line: &str) -> bool {
        lock(&self.0.parsed)
            .as_ref()
            .is_some_and(|cache| cache.line == line)
    }
}

fn parse_highlight_line(engine_state: &EngineState, line: &str) -> ParsedHighlight {
    trace!("highlighting: {line}");

    let mut working_set = StateWorkingSet::new(engine_state);
    // Color `use` without parse-time-loading modules (the `d` hitch on `use std`).
    working_set.skip_module_load = true;
    let block = parse(&mut working_set, None, line.as_bytes(), false);
    let flattened = flatten_block_with_externs(&working_set, &block);
    let global_span_offset = engine_state.next_span_start();
    let refinements = Refinements::of(&working_set, &block);
    let layout = Layout::new(
        line,
        &flattened.shapes,
        &refinements,
        &flattened.brackets,
        global_span_offset,
    );
    ParsedHighlight {
        block,
        errors: working_set.parse_errors.into(),
        skipped_module_load: working_set.skipped_module_load,
        delta: Arc::new(working_set.delta),
        shapes: Arc::new(flattened.shapes),
        layout: Arc::new(layout),
        global_span_offset,
    }
}

#[derive(Default)]
struct ResolvedExternals {
    surroundings: Option<(Option<AbsolutePathBuf>, Option<String>)>,
    seen: HashMap<String, (Instant, bool)>,
}

pub struct NuHighlighter {
    pub engine_state: Arc<EngineState>,
    pub stack: Arc<Stack>,
    cache: LineParseCache,
    /// The `PATH` programs are found on, read once per prompt.
    path: OnceLock<Option<String>>,
    /// Where the completion modules come from that a line is read with once it names them.
    on_demand: Option<Arc<OnDemand>>,
}

impl NuHighlighter {
    pub fn new(engine_state: Arc<EngineState>, stack: Arc<Stack>) -> Self {
        Self {
            engine_state,
            stack,
            cache: LineParseCache::default(),
            path: OnceLock::new(),
            on_demand: None,
        }
    }

    /// Read each line with the completion modules it names, from `on_demand`, once they land.
    #[must_use]
    pub(crate) fn loading_on_demand(mut self, on_demand: Arc<OnDemand>) -> Self {
        self.on_demand = Some(on_demand);
        self
    }

    /// The `PATH` programs are found on, read the first time a program is looked for.
    fn paths(&self) -> Option<&str> {
        self.path
            .get_or_init(|| quiet_path(&self.engine_state, &self.stack))
            .as_deref()
    }

    pub(crate) fn parse_cache(&self) -> LineParseCache {
        self.cache.clone()
    }

    /// The engine state `line` is read with, and its parse.
    fn parsed_line(&self, line: &str) -> (Arc<EngineState>, ParsedHighlight) {
        let engine_state =
            with_modules(self.on_demand.as_ref(), &self.engine_state, line, Wait::No);
        let parsed = self.cache.parsed(&engine_state, line);
        (engine_state, parsed)
    }
}

impl Highlighter for NuHighlighter {
    fn highlight(&self, line: &str, cursor: usize) -> StyledText {
        let (engine_state, parsed) = self.parsed_line(line);
        let cursor = Cursor::Editing(cursor);
        style_parsed(
            &engine_state,
            &self.stack,
            line,
            cursor,
            &parsed,
            &self.cache,
            || self.paths(),
        )
        .text
    }

    fn should_expand_abbr(&self, line: &str, cursor: usize, context: AbbrExpandContext) -> bool {
        let (_, parsed) = self.parsed_line(line);
        let global_cursor = cursor + parsed.global_span_offset;
        !parsed.shapes.iter().any(|(span, shape)| {
            span.contains(global_cursor)
                && match context {
                    AbbrExpandContext::WordAbbreviation => matches!(
                        shape,
                        FlatShape::String
                            | FlatShape::RawString
                            | FlatShape::StringInterpolation
                            | FlatShape::ExternalArg
                    ),
                    AbbrExpandContext::BangExpansion => false,
                }
        })
    }

    fn should_auto_pair(&self, context: &AutoPairContext<'_>) -> bool {
        let (open, close) = context.pair();
        let (line, cursor) = (context.buffer(), context.insertion_point());
        let config = self.stack.get_config(&self.engine_state);
        match context.action() {
            AutoPairAction::Open if context.selection().is_none() => {
                should_insert_pair(line, cursor, AutoPair { open, close }, &config.auto_pairs)
            }
            // reedline may pass another pair with this closer, like `«"`, so look up `""` itself.
            AutoPairAction::SkipExistingCloser => {
                let quote = AutoPair { open: close, close };
                !config.auto_pairs.pairs.contains(&quote)
                    || !(is_quote_in_code(line, cursor, close)
                        || is_escaped_quote(line, cursor, close))
            }
            AutoPairAction::BackspacePair => {
                open != close
                    || !(is_quote_in_code(line, cursor, close)
                        || is_escaped_quote(line, cursor.saturating_sub(open.len_utf8()), open))
            }
            // Wrapping a selection is always allowed, and so is any action reedline adds later.
            _ => true,
        }
    }

    fn hint_closer_offsets(
        &self,
        line: &str,
        cursor: usize,
        candidate: &str,
        closers: &str,
    ) -> Option<Vec<usize>> {
        let config = self.stack.get_config(&self.engine_state);
        candidate_closer_offsets(line, cursor, candidate, closers, &config.auto_pairs.pairs)
    }
}

/// Maps each of `closers`, the text after `cursor` in `line`, to the closer of the same pair in
/// `hint`, the history hint that would follow the cursor. Offsets are relative to `hint`.
///
/// The lexer reports matched brackets and ordinary single, double, and backtick quotes, including
/// pairs inside interpolated expressions. Raw string boundaries are not paired because their
/// closer includes `#` bytes. Interpolation candidates containing an unquoted `#` suppress all
/// delimiter mappings, which also rejects raw strings without duplicating lexer rules. A lexical
/// error, an unsupported (multibyte) closer, or an ambiguous ordered mapping also yields `None`.
/// `line` may be incomplete after an earlier partial acceptance; the text before `cursor` plus
/// `hint` is the syntax input for delimiter matching.
fn candidate_closer_offsets(
    line: &str,
    cursor: usize,
    hint: &str,
    closers: &str,
    pairs: &[AutoPair],
) -> Option<Vec<usize>> {
    let prefix = line.get(..cursor)?;
    let candidate = format!("{prefix}{hint}");
    let (_, error, pairs_found) = lex_with_delimiter_pairs(candidate.as_bytes(), 0, b"", b"", true);
    if error.is_some() {
        return None;
    }

    // Only pairs opened before the cursor and closed at or after it can close the existing closers.
    let candidate_closes: Vec<(usize, char)> = pairs_found
        .into_iter()
        .filter_map(|(open, close)| {
            if open >= cursor || close < cursor {
                return None;
            }
            let open = candidate.get(open..)?.chars().next()?;
            let close_char = candidate.get(close..)?.chars().next()?;
            pairs
                .contains(&AutoPair {
                    open,
                    close: close_char,
                })
                .then_some((close, close_char))
        })
        .collect();
    let offsets = unique_ordered_matches(closers, &candidate_closes)?;
    Some(offsets.into_iter().map(|at| at - cursor).collect())
}

/// Matches each of `closers` in order to exactly one position in `candidate_closes`.
///
/// Returns `None` when a closer has no match, when the assignment is ambiguous, or when a closer
/// is not a single byte.
fn unique_ordered_matches(closers: &str, candidate_closes: &[(usize, char)]) -> Option<Vec<usize>> {
    let wanted: Vec<char> = closers.chars().collect();
    if wanted.iter().any(|ch| ch.len_utf8() != 1) {
        return None;
    }
    let (mut earliest, mut from) = (Vec::with_capacity(wanted.len()), 0);
    for target in &wanted {
        let mut iter = candidate_closes.iter().enumerate().skip(from);
        let (i, (pos, _)) = iter.find(|(_, (_, c))| c == target)?;
        earliest.push(*pos);
        from = i + 1;
    }
    let (mut latest, mut upto) = (vec![0; wanted.len()], candidate_closes.len());
    for (w, target) in wanted.iter().enumerate().rev() {
        let mut iter = candidate_closes[..upto].iter().enumerate().rev();
        let (i, (pos, _)) = iter.find(|(_, (_, c))| c == target)?;
        latest[w] = *pos;
        upto = i;
    }
    (earliest == latest).then_some(earliest)
}

/// Whether typing the opening character of `pair` at `cursor` should also insert the closing one.
fn should_insert_pair(line: &str, cursor: usize, pair: AutoPair, config: &AutoPairsConfig) -> bool {
    let Some((before, after)) = line.split_at_checked(cursor) else {
        return true;
    };
    let AutoPairsConfig { pairs, also, .. } = config;

    // Right after a letter or digit, as in `don't`, an opener rarely starts a pair.
    if before.ends_with(char::is_alphanumeric) && !also.after_word.contains(&pair) {
        return false;
    }

    // Before other text, pair only if the next char closes a bracket, or is a quote in a string.
    let place = string_or_comment_at_end(before);
    let next_allows_pair = after.chars().next().is_none_or(|next| {
        next.is_whitespace()
            || pairs.iter().any(|p| p.open != p.close && p.close == next)
            || (matches!(place, Some(StringOrComment::String(_)))
                && matches!(next, '"' | '\'' | '`'))
    });
    if !next_allows_pair && !also.before_text.contains(&pair) {
        return false;
    }

    match place {
        Some(StringOrComment::String(_)) => also.in_string.contains(&pair),
        Some(StringOrComment::Comment) => also.in_comment.contains(&pair),
        None => true,
    }
}

/// Whether `quote` is a quote and `cursor` is outside strings and comments, as right after `"a"`
/// in `"a""b"`.
fn is_quote_in_code(line: &str, cursor: usize, quote: char) -> bool {
    matches!(quote, '"' | '\'' | '`')
        && line
            .get(..cursor)
            .is_some_and(|before| string_or_comment_at_end(before).is_none())
}

/// Whether `quote` at `at` is a `"` escaped by a backslash inside a `"` string.
fn is_escaped_quote(line: &str, at: usize, quote: char) -> bool {
    quote == '"'
        && line.get(..at).is_some_and(|before| {
            (before.len() - before.trim_end_matches('\\').len()) % 2 == 1
                && string_or_comment_at_end(before) == Some(StringOrComment::String('"'))
        })
}

#[derive(Debug, PartialEq, Eq)]
enum StringOrComment {
    /// A string opened with this quote.
    String(char),
    Comment,
}

/// Which of a string or a comment the end of `text` is inside, if any.
///
/// `lex` reports only the first error, so lexing resumes after it, or inside an unclosed bracket.
fn string_or_comment_at_end(mut text: &str) -> Option<StringOrComment> {
    loop {
        let (tokens, err) = lex(text.as_bytes(), 0, &[], &[], false);
        let resume = match err {
            // an unclosed string, or a raw string, which needs a closer like `'#`
            Some(ParseError::Unclosed(quote, ..))
                if matches!(quote.as_ref(), "\"" | "`")
                    || quote
                        .strip_prefix('\'')
                        .is_some_and(|sharps| sharps.bytes().all(|b| b == b'#')) =>
            {
                return quote.chars().next().map(StringOrComment::String);
            }
            Some(ParseError::Unclosed(_, open, ..)) => open.end,
            Some(err) => err.span().end,
            None => {
                let ends_in_comment = tokens.last().is_some_and(|token| {
                    token.contents == TokenContents::Comment && token.span.end == text.len()
                });
                return ends_in_comment.then_some(StringOrComment::Comment);
            }
        };
        match text.get(resume..) {
            // `resume > 0` keeps an error span ending at 0 from looping forever.
            Some(rest) if resume > 0 => text = rest,
            _ => return None,
        }
    }
}

/// Result of a syntax highlight operation
#[derive(Default)]
pub(crate) struct HighlightResult {
    pub(crate) text: StyledText,
    pub(crate) found_garbage: Option<Span>,
}

#[derive(Clone, Copy)]
enum Cursor {
    Editing(usize),
    Settled(usize),
}

impl Cursor {
    fn at(self) -> usize {
        match self {
            Self::Editing(at) | Self::Settled(at) => at,
        }
    }
}

pub(crate) fn highlight_syntax(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    cursor: usize,
) -> HighlightResult {
    let parsed = parse_highlight_line(engine_state, line);
    let path = OnceLock::new();
    style_parsed(
        engine_state,
        stack,
        line,
        Cursor::Settled(cursor),
        &parsed,
        &LineParseCache::default(),
        || {
            path.get_or_init(|| env::path_str(engine_state, stack, Span::unknown()).ok())
                .as_deref()
        },
    )
}

fn is_pending(line: &str, start: usize, end: usize, cursor: usize) -> bool {
    (start..=end).contains(&cursor) || (cursor > end && line[end..].trim().is_empty())
}

/// Styles `line` as it was `parsed`. `paths` is the `PATH` programs are found on, which is only
/// read where a program is looked for.
fn style_parsed<'p>(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    cursor: Cursor,
    parsed: &ParsedHighlight,
    cache: &LineParseCache,
    paths: impl Fn() -> Option<&'p str>,
) -> HighlightResult {
    let config = stack.get_config(engine_state);
    let styles = cache.styles(&config);
    let layout = parsed.layout.as_ref();
    let mut result = HighlightResult::default();
    result.text.buffer.reserve(layout.segments.len());

    let at = line.floor_char_boundary(cursor.at().min(line.len()));
    let marks = layout.matching(line, at);
    let mut push = |style: Style, from: usize, to: usize| {
        if from < to {
            let text = &line[from..to];
            match result.text.buffer.last_mut() {
                Some((last, buf)) if *last == style => buf.push_str(text),
                _ => result.text.buffer.push((style, text.to_owned())),
            }
        }
    };

    for &Segment { start, end, kind } in &layout.segments {
        let style = match kind {
            Kind::Gap => Style::new(),
            Kind::External(raw) => {
                let offset = parsed.global_span_offset;
                let resolved = config.highlight_resolved_externals
                    && cache.external_is_resolved(engine_state, stack, line, offset, raw, paths());
                styles.get(if resolved {
                    Slot::ExternalResolved
                } else {
                    Slot::External
                })
            }
            Kind::Slot(Slot::Garbage) => {
                result
                    .found_garbage
                    .get_or_insert_with(|| Span::new(start, end));
                if matches!(cursor, Cursor::Editing(_)) && is_pending(line, start, end, at) {
                    Slot::pending(&line[start..end]).map_or_else(Style::new, |s| styles.get(s))
                } else {
                    styles.get(Slot::Garbage)
                }
            }
            Kind::Slot(slot) => styles.get(slot),
        };
        let mut from = start;
        for &mark in marks
            .iter()
            .flatten()
            .filter(|&&m| (start..end).contains(&m))
        {
            push(style, from, mark);
            push(get_matching_brackets_style(style, &config), mark, mark + 1);
            from = mark + 1;
        }
        push(style, from, end);
    }

    result
}

/// Contents of `span` for `which`: the current line when the span is on it,
/// otherwise engine-state text (aliased externals).
fn span_text<'a>(
    line: &'a str,
    global_span_offset: usize,
    engine_state: &'a EngineState,
    span: Span,
) -> Cow<'a, str> {
    let start = span.start.saturating_sub(global_span_offset);
    let end = span.end.saturating_sub(global_span_offset);
    if span.start >= global_span_offset
        && let Some(slice) = line.get(start..end)
    {
        Cow::Borrowed(slice)
    } else {
        String::from_utf8_lossy(engine_state.get_span_contents(span))
    }
}

/// The `PATH` of `stack`, read as a prompt reads it while it is drawn: what converting it prints
/// is held for the line editor to show above the prompt, not written over it.
pub(crate) fn quiet_path(engine_state: &EngineState, stack: &Arc<Stack>) -> Option<String> {
    let mut engine = engine_state.clone();
    engine.set_editor_owned_output(true);
    let stack = Stack::with_parent(Arc::clone(stack))
        .reset_out_dest()
        .suppress_output()
        .suppress_stdin()
        .collect_value();
    env::path_str(&engine, &stack, Span::unknown()).ok()
}

/// Whether the word at `raw_span` names a program on `paths`, the `PATH` of `stack`.
fn resolves_on_path(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    global_span_offset: usize,
    raw_span: Span,
    paths: Option<&str>,
) -> bool {
    let word = span_text(line, global_span_offset, engine_state, raw_span);
    let word_os = OsStr::new(word.as_ref());
    let paths_os = paths.map(OsStr::new);
    if let Ok(cwd) = engine_state.cwd(Some(stack)) {
        which::which_in(word_os, paths_os, cwd).is_ok()
    } else {
        which::which_in_global(word_os, paths_os)
            .ok()
            .and_then(|mut i| i.next())
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{AutoPairsAlso, DeclId, VarId, default_color_config};
    use reedline::{AbbrExpandContext, AutoPairs, EditCommand, Highlighter, Reedline};
    use rstest::rstest;

    fn make_highlighter() -> NuHighlighter {
        NuHighlighter::new(Arc::new(EngineState::new()), Arc::new(Stack::new()))
    }

    /// A highlighter that knows the shell's commands, for lines whose arguments are parsed.
    fn shell_highlighter() -> NuHighlighter {
        static SHELL: std::sync::OnceLock<Arc<EngineState>> = std::sync::OnceLock::new();
        let engine_state = SHELL
            .get_or_init(|| {
                let default_ctx = nu_cmd_lang::create_default_context();
                Arc::new(nu_command::add_shell_command_context(default_ctx))
            })
            .clone();
        NuHighlighter::new(engine_state, Arc::new(Stack::new()))
    }

    /// The default style of the `color_config` key `key`.
    fn style(key: &str) -> Style {
        get_shape_color(key, &Config::default())
    }

    /// The style `text` is painted in when it is the first of `line` that reads so.
    fn style_of(h: &NuHighlighter, line: &str, text: &str) -> Style {
        let at = line.find(text).expect("the text is in the line");
        styles_at(h, line, line.len(), at..at + text.len())
            .into_iter()
            .reduce(|first, next| {
                assert_eq!(first, next, "{text:?} is of one style in {line:?}");
                first
            })
            .expect("the text is not empty")
    }

    /// The style of each byte in `range` of `line` painted with the cursor at `cursor`.
    fn styles_at(
        h: &NuHighlighter,
        line: &str,
        cursor: usize,
        range: std::ops::Range<usize>,
    ) -> Vec<Style> {
        let mut styles = Vec::new();
        for (style, text) in h.highlight(line, cursor).buffer {
            styles.extend(std::iter::repeat_n(style, text.len()));
        }
        styles[range].to_vec()
    }

    /// The positions of the characters of `line` painted with an underline, as the matching
    /// brackets are, when the cursor is at `cursor`.
    fn underlined(h: &NuHighlighter, line: &str, cursor: usize) -> Vec<usize> {
        let styles = styles_at(h, line, cursor, 0..line.len());
        (0..line.len())
            .filter(|&at| styles[at].is_underline)
            .collect()
    }

    #[test]
    fn highlight_reuses_parse_cache_for_the_same_line() {
        let h = make_highlighter();
        let line = "let x = [1, 2]";
        let first = h.highlight(line, 0);
        let second = h.highlight(line, 0);
        assert_eq!(first.render_simple(), second.render_simple());
        assert_eq!(first.raw_string(), line);

        // Cursor-only change must restyle matching brackets without re-parsing.
        let on_open = h.highlight(line, 8);
        let on_open_again = h.highlight(line, 8);
        assert_eq!(on_open.render_simple(), on_open_again.render_simple());
        assert_eq!(on_open.raw_string(), line);
    }

    /// A bracket inside a negated operand still finds its match, with the cursor after it.
    #[rstest]
    #[case::unary_minus("-(1 + 2)")]
    #[case::not_comparison("let a = true; not $a == (1 == 2)")]
    fn matching_brackets_inside_negation(#[case] line: &str) {
        let h = make_highlighter();
        let styled = h.highlight(line, line.len());
        let underlined: String = styled
            .buffer
            .iter()
            .filter(|(style, _)| style.is_underline)
            .map(|(_, text)| text.as_str())
            .collect();
        assert_eq!(underlined, "()", "matching brackets in {line:?}");
    }

    #[test]
    fn highlight_slices_cover_the_whole_line() {
        let h = make_highlighter();
        for line in [
            "",
            "ls",
            "use std/iter",
            "1 + 2",
            "{a: 1}",
            "def f [] { 1 }",
        ] {
            let styled = h.highlight(line, line.len());
            assert_eq!(
                styled.raw_string(),
                line,
                "lost text while styling {line:?}"
            );
        }
    }

    #[rstest]
    // 4-byte emoji
    #[case("\"hello 🎉\" hi", 7, false)] // first byte of 🎉
    #[case("\"hello 🎉\" hi", 9, false)] // third byte of 🎉
    #[case("\"hello 🎉\" hi", 13, true)] // after closing quote
    // 8-byte zwj emoji
    #[case("\"hello 🤝🏿\" hi", 9, false)] // inside 🤝
    #[case("\"hello 🤝🏿\" hi", 11, false)] // first byte of 🏿
    #[case("\"hello 🤝🏿\" hi", 13, false)] // inside 🏿
    #[case("\"hello 🤝🏿\" hi", 17, true)] // after closing quote
    // 3-byte unicode
    #[case("\"こんにちは\" hi", 2, false)] // inside こ
    #[case("\"こんにちは\" hi", 5, false)] // inside ん
    #[case("\"こんにちは\" hi", 13, false)] // start of は
    #[case("\"こんにちは\" hi", 18, true)] // after closing quote
    // raw string
    #[case("r#'hello'# hi", 4, false)] // inside 'e'
    #[case("r#'hello'# hi", 11, true)] // after closing #
    // string interpolation
    #[case("$\"hello\" hi", 0, false)] // $ — opening StringInterpolation span (0..2)
    #[case("$\"hello\" hi", 4, false)] // inside literal 'hello'
    #[case("$\"hello\" hi", 9, true)] // after closing quote
    // no string
    #[case("1 + 2", 0, true)]
    #[case("1 + 2", 2, true)]
    // suppress abbreviation expansion in external commands
    #[case("ls -la", 0, true)] // on 'ls'  — FlatShape::External
    #[case("ls -la", 3, false)] // on '-la' — FlatShape::ExternalArg
    #[case("bash -c \"echo hello\"", 0, true)] // on 'bash'            — FlatShape::External
    #[case("bash -c \"echo hello\"", 5, false)] // on '-c'              — FlatShape::ExternalArg
    #[case("bash -c \"echo hello\"", 10, false)] // inside "echo hello"  — FlatShape::ExternalArg
    fn test_should_expand_word_abbr(
        #[case] line: &str,
        #[case] cursor: usize,
        #[case] expected: bool,
    ) {
        let h = make_highlighter();
        assert_eq!(
            h.should_expand_abbr(line, cursor, AbbrExpandContext::WordAbbreviation),
            expected
        );
    }

    #[rstest]
    // bare bang expressions allow expansion
    #[case("!!", 0, true)]
    #[case("!!", 1, true)]
    #[case("!ls", 0, true)]
    #[case("!ls", 2, true)]
    #[case("!-1", 1, true)]
    // bang inside string literals does not suppress expansion
    #[case("\"!!\"", 1, true)]
    #[case("\"!ls\"", 2, true)]
    #[case("r#'!!'#", 3, true)]
    #[case("$\"!!\"", 2, true)]
    // bang as external arg does not suppress expansion
    #[case("bash -c !!", 9, true)]
    #[case("bash -c !ls", 9, true)]
    // bang inside a string that is itself an external arg — shape is ExternalArg, not String.
    // currently there is no way to avoid this
    #[case("echo \"hi !!\"", 9, true)]
    fn test_should_expand_abbr_bang(
        #[case] line: &str,
        #[case] cursor: usize,
        #[case] expected: bool,
    ) {
        let h = make_highlighter();
        assert_eq!(
            h.should_expand_abbr(line, cursor, AbbrExpandContext::BangExpansion),
            expected
        );
    }

    const DECLARED: &str = r##"
        def tmux-variables [] { [] }
        type tmux-format = [(text | "#{" tmux-expr "}")*]
        type tmux-expr = string@tmux-variables | ["#{" tmux-expr "}"]
                       | ["?" tmux-expr "," tmux-format "," tmux-format]
                       | [("==" | "!=") ":" tmux-expr "," tmux-expr]
        type tmux-target = [session: string (":" window: string ("." pane: string)?)?]
        extern tmux [-L: string, ...commands: string@(command --until [";"] --repeat)]
        extern "tmux new-window" [-d, -t: tmux-target, -F: tmux-format]
        type find-expr = (term: find-term (("-o" | "-a")? term: find-term)*)
        type find-term = ("!" term: find-term | "(" expr: find-expr ")"
                       | -name: glob | -type: string@[f d l]
                       | -exec: string@(command --until [";" "+"]) | -print)
        extern find [...start: path, ...expr: find-expr]
        type ssh-target = [(user: string "@")? host: string (":" port: int)?]
        extern ssh [destination: ssh-target, ...command: string@(remote destination)]
    "##;

    fn declaring(source: &str) -> NuHighlighter {
        static CLI: std::sync::OnceLock<EngineState> = std::sync::OnceLock::new();
        let mut engine_state = CLI
            .get_or_init(|| {
                let default_ctx = nu_cmd_lang::create_default_context();
                crate::add_cli_context(nu_command::add_shell_command_context(default_ctx))
            })
            .clone();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let _ = parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{:?}",
            working_set.parse_errors
        );
        engine_state
            .merge_delta(working_set.render())
            .expect("merge");
        NuHighlighter::new(Arc::new(engine_state), Arc::new(Stack::new()))
    }

    fn assert_token_styles(h: &NuHighlighter, line: &str, expected: &[(&str, &str)]) {
        for &(token, key) in expected {
            assert_eq!(
                style_of(h, line, token),
                style(key),
                "{token:?} in {line:?}"
            );
        }
    }

    #[test]
    fn slots_layout_refinements_signatures_and_completion_language() {
        let span = Span::unknown();
        #[rustfmt::skip]
        let shapes = [
            FlatShape::Binary, FlatShape::Block, FlatShape::Bool, FlatShape::Closure,
            FlatShape::Custom(DeclId::new(0)), FlatShape::DateTime, FlatShape::Directory,
            FlatShape::External(Box::new(span)), FlatShape::ExternalArg,
            FlatShape::ExternalResolved,
            FlatShape::Filepath, FlatShape::Flag, FlatShape::Float, FlatShape::Garbage,
            FlatShape::GlobInterpolation, FlatShape::GlobPattern, FlatShape::Int,
            FlatShape::InternalCall(DeclId::new(0)), FlatShape::Keyword, FlatShape::List,
            FlatShape::Literal, FlatShape::MatchPattern, FlatShape::Nothing, FlatShape::Operator,
            FlatShape::Pipe, FlatShape::Range, FlatShape::RawString, FlatShape::Record,
            FlatShape::Redirection, FlatShape::Signature, FlatShape::String,
            FlatShape::StringInterpolation, FlatShape::Subcommand, FlatShape::Table,
            FlatShape::Variable(VarId::new(0)), FlatShape::VarDecl(VarId::new(0)),
        ];
        for shape in shapes {
            assert_eq!(Slot::of(&shape).key(), shape.as_str(), "{shape:?}");
        }
        let defaults = default_color_config();
        for (place, slot) in Slot::ALL.into_iter().enumerate() {
            assert_eq!(slot as usize, place, "{slot:?}");
            assert!(defaults.contains_key(slot.key()), "{}", slot.key());
        }

        let h = shell_highlighter();
        for line in [
            "",
            "echo \"abc",
            "if true { 1 } else {",
            "let a = ()",
            "$\"é(1 + 2)é\" | str trim # ü",
            "alias ll = ls -l; ll",
            "def f [a: oneof<int, string>, --flag(-f): int = 5, ...rest] { }",
        ] {
            let layout = parse_highlight_line(&h.engine_state, line).layout;
            let mut at = 0;
            for seg in &layout.segments {
                assert!(
                    seg.start == at && seg.end > seg.start,
                    "{seg:?} in {line:?}"
                );
                at = seg.end;
            }
            assert_eq!(at, line.len());
        }

        for (line, key) in [("10kb", "shape_filesize"), ("5min", "shape_duration")] {
            assert_eq!(style_of(&h, line, line), style(key));
            assert!(style(key) != style("shape_int") && style(key) != style("shape_string"));
        }
        assert_token_styles(&h, "1..10", &[("..", "shape_range"), ("10", "shape_int")]);
        assert_eq!(
            styles_at(&h, "1..2..10", 0, 1..3),
            [style("shape_range"); 2]
        );
        assert_eq!(
            styles_at(&h, "1..2..10", 0, 4..6),
            [style("shape_range"); 2]
        );

        let member = style("shape_cell_path");
        for (line, part) in [
            ("$env.PATH.0", "PATH"),
            ("$env.PATH.0", "0"),
            ("ls | get name", "name"),
            ("ls | where size > 1", "size"),
        ] {
            assert_eq!(style_of(&h, line, part), member);
        }
        assert_ne!(member, style("shape_string"));

        let (ty, op, name) = (
            style("shape_type"),
            style("shape_operator"),
            style("shape_signature"),
        );
        let sig = "def f [a: oneof<int, string>, b?: int = 5, --flag(-f): bool = true] { }";
        let open = sig.find("<int").expect("angle");
        assert_eq!(styles_at(&h, sig, 0, open..open + 5), [op, ty, ty, ty, op]);
        let between = sig.find("string>,").expect("comma") + 7;
        assert_eq!(styles_at(&h, sig, 0, between..between + 1), [name]);
        #[rustfmt::skip]
        assert_token_styles(&h, sig, &[
            ("oneof", "shape_type"), ("string", "shape_type"), ("--flag", "shape_flag"),
            ("-f", "shape_flag"), ("5", "shape_int"),
            ("true", "shape_bool"), ("a:", "shape_signature"),
        ]);
        #[rustfmt::skip]
        assert_token_styles(&h, "def f [r: record<name: string, size: int>] { }", &[
            ("name", "shape_signature"), ("string", "shape_type"),
            ("size", "shape_signature"), ("int", "shape_type"),
        ]);

        let ext =
            r#"extern tool [--[no-]track(-t), "-c:<s: string@[v a]>": string, host: string@hosts]"#;
        #[rustfmt::skip]
        assert_token_styles(&h, ext, &[
            ("track", "shape_flag"), ("[no-]", "shape_operator"), ("-t", "shape_flag"),
            ("\"-c:", "shape_flag"), ("hosts", "shape_keyword"), ("host:", "shape_signature"),
        ]);
        let (at, after) = (
            ext.find("@hosts").unwrap(),
            ext.find(">\": string").unwrap() + 4,
        );
        assert_eq!(styles_at(&h, ext, 0, at..at + 1), [op]);
        assert_eq!(styles_at(&h, ext, 0, after..after + 6), [ty; 6]);

        let alias = r#"type target = [(user: string "@")? host: string] | ["." local: string]"#;
        #[rustfmt::skip]
        assert_token_styles(&h, alias, &[
            ("\"@\"", "shape_string"), ("?", "shape_operator"),
            ("|", "shape_pipe"), ("\".\"", "shape_string"),
        ]);
        let user = alias.find("user: string").unwrap() + 6;
        assert_eq!(styles_at(&h, alias, 0, user..user + 6), [ty; 6]);
    }

    /// A call is painted as its declaration reads it or not at all, and which of the two is
    /// for its words to say: one that would take more to read than a key press is to wait for
    /// is left as any other program's, the first of its words as the last.
    #[test]
    fn a_declared_call_that_takes_too_much_to_read_is_not_painted_by_halves() {
        let h = declaring(DECLARED);
        let painted = |terms: usize| {
            let line = format!("find .{} -name x", " -type l".repeat(terms));
            ["-type", "l", "-name"].map(|word| style_of(&h, &line, word))
        };
        let [flag, value, last] = painted(8);
        assert!(flag == style("shape_flag") && value == style("shape_string") && last == flag);
        let [flag, value, last] = painted(1000);
        assert!(flag != style("shape_flag") && value == flag && last == flag);
    }

    #[test]
    fn declared_extern_brackets_pending_errors_cursor_stability_and_caches() {
        // With the wrappers nu_scripts declares, which hand the rest of the line to `find`.
        let wrappers = include_str!("../../../tests/fixtures/wrappers.nu");
        let h = declaring(&format!("{DECLARED}\n{wrappers}"));
        let (op, string, arg) = (
            style("shape_operator"),
            style("shape_string"),
            style("shape_externalarg"),
        );
        let line = "tmux new-window -F '#{?#{==:#{pane_current_command},vim},a,b}' -t work:2.1";
        #[rustfmt::skip]
        assert_token_styles(&h, line, &[
            ("'", "shape_externalarg"), ("#{?", "shape_operator"),
            ("pane_current_command", "shape_string"), ("-t", "shape_flag"),
        ]);
        let (branches, target) = (line.find(",a,b}").unwrap(), line.find("work:2.1").unwrap());
        assert_eq!(
            styles_at(&h, line, line.len(), branches..branches + 5),
            [op, arg, op, arg, op]
        );
        let want_target = [string, string, string, string, op, string, op, string];
        assert_eq!(
            styles_at(&h, line, line.len(), target..target + 8),
            want_target
        );
        let ssh_want = [
            ("bob", "shape_string"),
            ("@", "shape_operator"),
            ("22", "shape_int"),
        ];
        assert_token_styles(&h, "ssh bob@host:22", &ssh_want);

        for find_line in [
            "^find . '(' -name '*.tmp' -o -type f ')' -exec rm '{}' +",
            "sudo find . '(' -name '*.tmp' -o -type f ')' -exec rm '{}' +",
        ] {
            #[rustfmt::skip]
            assert_token_styles(&h, find_line, &[
                ("-name", "shape_flag"), ("-o", "shape_flag"), ("*.tmp", "shape_filepath"),
                ("rm", "shape_external"), ("+", "shape_operator"),
            ]);
        }
        assert_eq!(
            style_of(&h, "sudo find . -type f", "find"),
            style("shape_external")
        );

        let fmt = "tmux new-window -F '#{?#{==:#{pane_current_command},vim},a,b}'";
        let (open, close) = (fmt.find("#{").unwrap() + 1, fmt.rfind('}').unwrap());
        assert_eq!(underlined(&h, fmt, open), [open, close]);
        let (inner, inner_close) = (fmt.find("#{p").unwrap() + 1, fmt.find("},vim").unwrap());
        assert_eq!(underlined(&h, fmt, inner), [inner, inner_close]);
        let (fp, lp, rp) = ("^find . '(' -name x ')'", 9, 21);
        assert_eq!(underlined(&h, fp, lp), [lp, rp]);

        let long_tmux = concat!(
            "tmux new-window -F '#{?#{==:#{pane_current_command},vim},a,b}'",
            " -t work:2.1 ; new-window -d",
        );
        for typed in [
            long_tmux,
            "sudo find . '(' ! -name '*.tmp' -o -type f ')' -exec rm '{}' +",
            "ssh bob@host:22 uptime",
        ] {
            for end in (0..=typed.len()).filter(|&e| typed.is_char_boundary(e)) {
                assert_eq!(h.highlight(&typed[..end], end).raw_string(), &typed[..end]);
            }
        }
        let partial = "tmux new-window -F '#{?#{==:#{pane_cur";
        let partial_want = [("#{?", "shape_operator"), ("pane_cur", "shape_string")];
        assert_token_styles(&h, partial, &partial_want);

        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("ran");
        let src = format!(
            "def tmux-variables [] {{ 'x' | save '{}'; [pane_id] }}\n{}",
            marker.to_string_lossy().replace('\\', "/"),
            DECLARED.replacen("def tmux-variables [] { [] }", "", 1)
        );
        let h_guard = declaring(&src);
        let guard_line = "tmux new-window -F '#{pane_id}#{?#{==:#{pane_current_command},vim},a,b}'";
        for end in 0..=guard_line.len() {
            h_guard.highlight(&guard_line[..end], end);
        }
        assert!(style_of(&h_guard, guard_line, "pane_id") == string && !marker.exists());

        let sh = shell_highlighter();
        #[rustfmt::skip]
        let bracket_cases: &[(&str, usize, &[usize])] = &[
            ("if true { 1 } else { 2 }", 23, &[19, 23]),
            ("if true { 1 } else { 2 }", 19, &[19, 23]),
            ("let x = 1; match $x { 1 => 2 }", 20, &[20, 29]), ("let a = ()", 8, &[8, 9]),
            ("(1 + 2) | math abs", 7, &[0, 6]), ("[1, [2], 3]", 0, &[0, 10]),
            ("[1, [2], 3]", 4, &[4, 6]), ("echo \"(\" (1)", 9, &[9, 11]),
            ("(1) # (", 0, &[0, 2]), ("def f [a: int] { }", 6, &[6, 13]),
            ("(1 + 2", 0, &[]), ("(1 + 2]", 0, &[]), ("(1 + 2)", 3, &[]), ("1 + (2)", 0, &[]),
        ];
        for &(bline, cursor, expected) in bracket_cases {
            assert_eq!(
                underlined(&sh, bline, cursor),
                expected,
                "{bline:?}@{cursor}"
            );
        }

        let garbage = style("shape_garbage");
        for (gline, cursor) in [
            ("echo $e", 7),
            ("1 +", 3),
            ("1 + ", 4),
            ("$", 1),
            ("echo $e", 6),
        ] {
            assert!(!styles_at(&sh, gline, cursor, 0..gline.len()).contains(&garbage));
        }
        assert_eq!(style_of(&sh, "echo $e", "$e"), style("shape_variable"));
        for (gline, cursor) in [("echo $e | ls", 12), ("echo $e", 2), ("echo $e | ls", 8)] {
            assert_eq!(styles_at(&sh, gline, cursor, 5..7), [garbage, garbage]);
        }
        let settled = highlight_syntax(&sh.engine_state, &Stack::new(), "echo $e", 7);
        assert_eq!(settled.found_garbage, Some(Span::new(5, 7)));
        assert_eq!(
            settled.text.buffer.last().map(|(s, t)| (t.as_str(), *s)),
            Some(("$e", garbage))
        );

        let plain = "ls | where size > 10kb | get name # é";
        let first = sh.highlight(plain, 0).buffer;
        for c in (0..=plain.len()).filter(|&at| plain.is_char_boundary(at)) {
            assert_eq!(sh.highlight(plain, c).buffer, first);
        }

        let (caches, cfg) = (LineParseCache::default(), Arc::new(Config::default()));
        assert!(Arc::ptr_eq(&caches.styles(&cfg), &caches.styles(&cfg)));
        assert!(!Arc::ptr_eq(
            &caches.styles(&cfg),
            &caches.styles(&Arc::new(Config::default()))
        ));
        let (eng, stk, miss) = (
            EngineState::new(),
            Stack::new(),
            "definitely-not-a-program-here",
        );
        let sp = Span::new(eng.next_span_start(), eng.next_span_start() + miss.len());
        assert!(!caches.external_is_resolved(&eng, &stk, miss, sp.start, sp, None));
        assert!(!caches.external_is_resolved(&eng, &stk, miss, sp.start, sp, None));
        assert_eq!(lock(&caches.0.externals).seen.len(), 1);
    }

    #[rstest]
    // strings
    #[case("echo \"abc", Some(StringOrComment::String('"')))]
    #[case("echo \"abc\"", None)]
    #[case("echo 'ab\"c", Some(StringOrComment::String('\'')))]
    #[case("echo `abc", Some(StringOrComment::String('`')))]
    #[case("echo r#'abc", Some(StringOrComment::String('\'')))]
    #[case("echo r#'abc'#", None)]
    #[case("echo r#'#", Some(StringOrComment::String('\'')))]
    #[case("echo r#'# x'#", None)]
    #[case("echo r##'abc'#", Some(StringOrComment::String('\'')))]
    #[case("echo \"a\nb", Some(StringOrComment::String('"')))]
    #[case("echo \"a\\\"b", Some(StringOrComment::String('"')))]
    #[case("echo 'a\\'", None)]
    // strings nested in brackets
    #[case("echo (\"x", Some(StringOrComment::String('"')))]
    #[case("if true {\n  echo \"x", Some(StringOrComment::String('"')))]
    // string interpolation: the inside of `(...)` is code
    #[case("echo $\"abc ", Some(StringOrComment::String('"')))]
    #[case("echo $\"abc (", None)]
    #[case("echo $\"abc (1 + ", None)]
    #[case("echo $\"abc (\"x", Some(StringOrComment::String('"')))]
    #[case("echo $\"abc (1) ", Some(StringOrComment::String('"')))]
    // comments
    #[case("echo foo # c", Some(StringOrComment::Comment))]
    #[case("# c", Some(StringOrComment::Comment))]
    #[case("def f [] {\n  # c", Some(StringOrComment::Comment))]
    #[case("echo foo#bar", None)]
    #[case("echo foo # c\necho ", None)]
    #[case("echo foo # \"c", Some(StringOrComment::Comment))]
    // lex errors earlier in the line
    #[case("echo ) \"x", Some(StringOrComment::String('"')))]
    #[case("echo ) x", None)]
    #[case("ls && echo \"abc", Some(StringOrComment::String('"')))]
    fn test_string_or_comment_at_end(
        #[case] text: &str,
        #[case] expected: Option<StringOrComment>,
    ) {
        assert_eq!(string_or_comment_at_end(text), expected);
    }

    #[rstest]
    // plain code
    #[case("echo ", 5, "()", true)]
    #[case("echo ", 5, "\"\"", true)]
    #[case("echo ()", 6, "[]", true)]
    #[case("echo  x", 5, "()", true)]
    #[case("echo \nls", 5, "()", true)]
    // inside a string or comment
    #[case("echo \"abc ", 10, "()", false)]
    #[case("echo \"abc \"", 10, "()", false)]
    #[case("echo \"abc ", 10, "''", false)]
    #[case("echo foo # ", 11, "()", false)]
    // right after a word
    #[case("echo don", 8, "''", false)]
    #[case("echo foo", 8, "()", false)]
    #[case("echo $", 6, "\"\"", true)]
    #[case("echo foo_", 9, "[]", true)]
    // in front of other text
    #[case("echo foo", 5, "()", false)]
    #[case("echo foo", 5, "\"\"", false)]
    #[case("echo \"foo\"", 5, "()", false)]
    fn test_should_insert_pair(
        #[case] line: &str,
        #[case] cursor: usize,
        #[case] pair: AutoPair,
        #[case] expected: bool,
    ) {
        assert_eq!(
            should_insert_pair(line, cursor, pair, &AutoPairsConfig::default()),
            expected
        );
    }

    #[rstest]
    // the closer of a pair whose two characters differ
    #[case(&["<>"], "echo <>", 6, "<>", true)]
    #[case(&["\\/"], "echo \\/", 6, "\\/", true)]
    #[case(&["()", "<)"], "echo )", 5, "<)", true)]
    #[case(&["()", "**"], "echo *", 5, "()", false)]
    #[case(&["()", "[]"], "echo >", 5, "()", false)]
    fn test_should_insert_pair_with_pairs(
        #[case] pairs: &[&str],
        #[case] line: &str,
        #[case] cursor: usize,
        #[case] pair: AutoPair,
        #[case] expected: bool,
    ) {
        let config = AutoPairsConfig {
            pairs: pairs.iter().map(|pair| pair.parse().unwrap()).collect(),
            ..Default::default()
        };
        assert_eq!(should_insert_pair(line, cursor, pair, &config), expected);
    }

    const PAREN: AutoPair = AutoPair {
        open: '(',
        close: ')',
    };
    const BRACKET: AutoPair = AutoPair {
        open: '[',
        close: ']',
    };

    #[rstest]
    #[case("echo \"abc ", 10, AutoPairsAlso { in_string: vec![PAREN], ..Default::default() })]
    #[case("echo \"abc \"", 10, AutoPairsAlso { in_string: vec![PAREN], ..Default::default() })]
    #[case("echo r#'abc '#", 12, AutoPairsAlso { in_string: vec![PAREN], ..Default::default() })]
    #[case("echo foo # ", 11, AutoPairsAlso { in_comment: vec![PAREN], ..Default::default() })]
    #[case("echo foo", 8, AutoPairsAlso { after_word: vec![PAREN], ..Default::default() })]
    #[case("echo foo", 5, AutoPairsAlso { before_text: vec![PAREN], ..Default::default() })]
    fn test_should_insert_pair_with_also(
        #[case] line: &str,
        #[case] cursor: usize,
        #[case] also: AutoPairsAlso,
    ) {
        let config = AutoPairsConfig {
            also,
            ..Default::default()
        };
        assert!(should_insert_pair(line, cursor, PAREN, &config));
        assert!(!should_insert_pair(line, cursor, BRACKET, &config));
    }

    #[test]
    fn test_should_insert_pair_with_also_for_another_place() {
        let config = AutoPairsConfig {
            also: AutoPairsAlso {
                after_word: vec![PAREN],
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(!should_insert_pair("echo \"a foo", 11, PAREN, &config));
    }

    #[rstest]
    // in code
    #[case("echo \"foo\"", 5, '"', true)]
    #[case("echo 'a''b'", 8, '\'', true)]
    #[case("echo ``", 5, '`', true)]
    // inside a string or comment
    #[case("echo r#'abc'#", 11, '\'', false)]
    #[case("echo $\"a (\"x\")\"", 12, '"', false)]
    #[case("echo foo # \"\"", 12, '"', false)]
    // not a quote
    #[case("{||}", 2, '|', false)]
    fn test_is_quote_in_code(
        #[case] line: &str,
        #[case] cursor: usize,
        #[case] quote: char,
        #[case] expected: bool,
    ) {
        assert_eq!(is_quote_in_code(line, cursor, quote), expected);
    }

    #[rstest]
    // in a `"` string
    #[case("echo \"a\\", 8, true)]
    #[case("echo \"a\\\\", 9, false)]
    #[case("echo \"a\\\\\\", 10, true)]
    #[case("echo $\"a\\", 9, true)]
    // where a backslash does not escape
    #[case("echo 'a\\", 8, false)]
    #[case("echo `a\\", 8, false)]
    #[case("echo r#'a\\", 10, false)]
    #[case("echo # a\\", 9, false)]
    #[case("echo $\"(ls C:\\", 14, false)]
    fn test_is_escaped_quote(#[case] line: &str, #[case] at: usize, #[case] expected: bool) {
        assert_eq!(is_escaped_quote(line, at, '"'), expected);
    }

    fn auto_pair_editor(config: Config) -> Reedline {
        let auto_pairs = AutoPairs::new(config.auto_pairs.pairs.iter().map(|p| (p.open, p.close)));
        let mut engine_state = EngineState::new();
        engine_state.set_config(config);
        let h = NuHighlighter::new(Arc::new(engine_state), Arc::new(Stack::new()));
        Reedline::create()
            .with_highlighter(Box::new(h))
            .with_auto_pairs(auto_pairs)
    }

    #[rstest]
    // moves over or deletes the pair
    #[case(&["\"\""], "echo \"abc\"", 9, EditCommand::InsertChar('"'), "echo \"abc\"", 10)]
    #[case(&["\"\""], "echo \"\"", 6, EditCommand::Backspace, "echo ", 5)]
    #[case(&["«\""], "echo «x\"", 8, EditCommand::InsertChar('"'), "echo «x\"", 9)]
    #[case(&["«\"", "\"\""], "echo «\"", 7, EditCommand::Backspace, "echo ", 5)]
    #[case(&["\"\""], "echo \"a\\\\\"", 9, EditCommand::InsertChar('"'), "echo \"a\\\\\"", 10)]
    #[case(&["''"], "echo 'a\\'", 8, EditCommand::InsertChar('\''), "echo 'a\\'", 9)]
    // types or deletes one character as usual
    #[case(&["\"\""], "echo \"foo\"", 5, EditCommand::InsertChar('"'), "echo \"\"foo\"", 6)]
    #[case(&["\"\""], "echo \"a\"\"b\"", 8, EditCommand::Backspace, "echo \"a\"b\"", 7)]
    #[case(&["\"\""], "echo \"a\\\"", 8, EditCommand::InsertChar('"'), "echo \"a\\\"\"", 9)]
    #[case(&["\"\""], "echo \"a\\\"\"", 9, EditCommand::Backspace, "echo \"a\\\"", 8)]
    // a `"` is a quote whenever `""` is a pair
    #[case(&["«\"", "\"\""], "echo \"foo\"", 5, EditCommand::InsertChar('"'), "echo \"\"foo\"", 6)]
    #[case(&["«\"", "\"\""], "echo «x\"", 8, EditCommand::InsertChar('"'), "echo «x\"\"", 9)]
    fn test_should_auto_pair(
        #[case] pairs: &[&str],
        #[case] line: &str,
        #[case] cursor: usize,
        #[case] command: EditCommand,
        #[case] expected_line: &str,
        #[case] expected_cursor: usize,
    ) {
        let mut config = Config::default();
        config.auto_pairs.pairs = pairs.iter().map(|pair| pair.parse().unwrap()).collect();
        let mut line_editor = auto_pair_editor(config);
        line_editor.run_edit_commands(&[
            EditCommand::InsertString(line.into()),
            EditCommand::MoveToPosition {
                position: cursor,
                select: false,
            },
            command,
        ]);
        assert_eq!(line_editor.current_buffer_contents(), expected_line);
        assert_eq!(line_editor.current_insertion_point(), expected_cursor);
    }

    #[test]
    fn test_should_auto_pair_wraps_selection_in_string() {
        let mut line_editor = auto_pair_editor(Config::default());
        line_editor.run_edit_commands(&[
            EditCommand::InsertString("echo \"foo\"".into()),
            EditCommand::MoveToPosition {
                position: 6,
                select: false,
            },
            EditCommand::MoveToPosition {
                position: 9,
                select: true,
            },
            EditCommand::InsertChar('('),
        ]);
        assert_eq!(line_editor.current_buffer_contents(), "echo \"(foo)\"");
    }

    #[test]
    fn hint_closer_offsets_maps_quotes_brackets_interpolations_and_configured_pairs() {
        let def_pairs = &AutoPairsConfig::default().pairs;
        let closer_offsets = |line, cur, hint, closers| {
            candidate_closer_offsets(line, cur, hint, closers, def_pairs)
        };
        type Case = (
            &'static str,
            usize,
            &'static str,
            &'static str,
            Option<&'static [usize]>,
        );
        let cases: &[Case] = &[
            ("f()", 2, r#"")")"#, ")", Some(&[3])),
            (r#"f(")"#, 3, r#")")"#, ")", Some(&[2])),
            ("f(())", 3, "x))", "))", Some(&[1, 2])),
            (r#"echo "hel""#, 9, r#"lo""#, r#"""#, Some(&[2])),
            ("echo 'hel'", 9, "lo'", "'", Some(&[2])),
            ("echo `hel`", 9, "lo`", "`", Some(&[2])),
            (r#"echo "hel\"""#, 11, r#"lo""#, r#"""#, Some(&[2])),
            (r#"f("hel")"#, 6, r#"lo")"#, r#"")"#, Some(&[2, 3])),
            (
                r#"echo $"([1])""#,
                10,
                r#" 2] | length)""#,
                r#"])""#,
                Some(&[2, 12, 13]),
            ),
            (
                r#"echo $"([{x: 1}])""#,
                14,
                r#", y: 2}] | length)""#,
                r#"}])""#,
                Some(&[6, 7, 17, 18]),
            ),
            (
                r#"echo $"([])""#,
                9,
                r#"")]} ", 1] | length)""#,
                r#"])""#,
                Some(&[9, 19, 20]),
            ),
            (r#"echo $"([1])""#, 10, r#"} | length)""#, r#"])""#, None),
        ];
        for &(src, cur, hint, closers, want) in cases {
            assert_eq!(
                closer_offsets(src, cur, hint, closers).as_deref(),
                want,
                "{src} | {hint}"
            );
        }

        assert!(unique_ordered_matches(")", &[(4, ')'), (5, ')')]).is_none());
        assert!(unique_ordered_matches("🎉", &[(4, '🎉')]).is_none());

        let pairs: [AutoPair; 1] = ["()".parse().unwrap()];
        assert_eq!(
            candidate_closer_offsets("f()", 2, r#"")")"#, ")", &pairs),
            Some(vec![3])
        );
        assert!(candidate_closer_offsets("f()", 2, "x)", ")", &[]).is_none());
        assert!(candidate_closer_offsets(r#"echo "hel""#, 9, r#"lo""#, r#"""#, &pairs).is_none());

        let mut config = Config::default();
        config.auto_pairs.pairs = vec!["()".parse().unwrap()];
        let mut engine_state = EngineState::new();
        engine_state.set_config(config);
        let h = NuHighlighter::new(Arc::new(engine_state), Arc::new(Stack::new()));
        assert_eq!(h.hint_closer_offsets("f()", 2, "x)", ")"), Some(vec![1]));
        assert_eq!(h.hint_closer_offsets("[]", 1, "x]", "]"), None);
        assert_eq!(
            make_highlighter().hint_closer_offsets("[]", 1, "x]", "]"),
            Some(vec![1])
        );
    }

    #[test]
    fn resolved_externals_path_conversion_routes_output_caches_and_isolates_stdin() {
        use nu_engine::eval_block;
        use nu_parser::parse;
        use nu_protocol::{PipelineData, debugger::WithoutDebug, engine::StateWorkingSet};

        let mut engine_state = crate::add_cli_context(nu_command::add_shell_command_context(
            nu_cmd_lang::create_default_context(),
        ));
        engine_state.add_env_var(
            "PWD".into(),
            nu_protocol::Value::test_string(
                std::env::current_dir()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            ),
        );
        let config = Config {
            highlight_resolved_externals: true,
            ..Default::default()
        };
        engine_state.set_config(config);

        let path_var = if cfg!(windows) { "Path" } else { "PATH" };
        let setup = format!(
            "$env.{path_var} = ['a']; $env.ENV_CONVERSIONS = {{ {path_var}: {{ to_string: {{|v| \
             print 'path-conv'; \
             let err = (try {{ input; 'read' }} catch {{|e| $e.msg }}); \
             print $err; \
             ($v | str join ':') \
             }} }} }}"
        );

        let mut stack = Stack::new();
        {
            let mut working_set = StateWorkingSet::new(&engine_state);
            let block = parse(&mut working_set, None, setup.as_bytes(), false);
            assert!(
                working_set.parse_errors.is_empty(),
                "setup parse errors: {:?}",
                working_set.parse_errors
            );
            engine_state.merge_delta(working_set.render()).unwrap();
            eval_block::<WithoutDebug>(&engine_state, &mut stack, &block, PipelineData::empty())
                .unwrap();
        }

        let engine_state = Arc::new(engine_state);
        engine_state.job_output.hold_for_test();
        let highlighter = NuHighlighter::new(Arc::clone(&engine_state), Arc::new(stack));

        // First highlight with an external token evaluates the converter once, routed and isolated.
        let _ = highlighter.highlight("^definitely_missing_cmd", 0);
        let first = engine_state.job_output.drain();
        assert_eq!(
            first.as_deref(),
            Some("path-conv\nInteractive input is unavailable in this context\n")
        );

        // Subsequent highlights reuse OnceLock without re-evaluating the converter.
        let _ = highlighter.highlight("^definitely_missing_cmd", 0);
        let _ = highlighter.highlight("^another_missing_cmd", 0);
        assert_eq!(engine_state.job_output.drain(), None);
    }
}
