use crate::{
    completions::on_demand::{OnDemand, Wait, with_modules},
    status_line::Faults,
    syntax_layout::{Layout, Paint},
};
use log::trace;
use nu_ansi_term::Style;
use nu_color_config::{get_matching_brackets_style, get_shape_color};
use nu_engine::env;
use nu_parser::{
    FlatShape, TokenContents, flatten_block_with_externs, lex, lex_with_delimiter_pairs, parse,
};
use nu_protocol::{
    AutoPair, AutoPairsConfig, Config, ParseError, Span,
    ast::Block,
    engine::{EngineState, Stack, StateDelta, StateWorkingSet},
};
use nu_utils::time::Instant;
use reedline::{AbbrExpandContext, AutoPairAction, AutoPairContext, Highlighter, StyledText};
use std::{
    collections::{HashMap, VecDeque},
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
    /// What this parse added to the engine state, such as the blocks of
    /// closures and the commands the line defines.
    pub(crate) delta: Arc<StateDelta>,
    /// Errors from parsing and type checking the line, in the order found.
    pub(crate) errors: Arc<[ParseError]>,
    /// A `use` in the line was parsed without loading its module, so the
    /// names it imports are unknown to this parse.
    pub(crate) skipped_module_load: bool,
    shapes: Arc<Vec<(Span, FlatShape)>>,
    pub(crate) layout: Arc<Layout>,
    pub(crate) global_span_offset: usize,
}

impl ParsedHighlight {
    /// A working set that sees what the parse added, for walking `block`.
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

/// How many parses are kept: the status line also reads the line up to the word being typed.
const PARSES_KEPT: usize = 2;

/// How long it is remembered whether a program is there.
const PROGRAM_LIFETIME: Duration = Duration::from_secs(3);

/// What was worked out about the lines of a prompt, shared by the highlighter, the status line
/// and the completer: a keystroke parses the line once, and the `PATH` is read once.
#[derive(Clone, Default)]
pub(crate) struct LineParseCache(Arc<Kept>);

#[derive(Default)]
struct Kept {
    /// The last [`PARSES_KEPT`] parses, the latest first.
    parses: Mutex<VecDeque<HighlightCache>>,
    path: OnceLock<Option<String>>,
    programs: Mutex<HashMap<String, (Instant, bool)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl LineParseCache {
    /// The parse of `line`, from the cache when one of the last ones was of the same
    /// line against the same engine state.
    pub(crate) fn parsed(&self, engine_state: &EngineState, line: &str) -> ParsedHighlight {
        let engine = HighlightEngineKey::of(engine_state);
        if let Some(cache) = lock(&self.0.parses)
            .iter()
            .find(|cache| cache.line == line && cache.engine == engine)
        {
            return cache.parsed.clone();
        }

        let parsed = parse_highlight_line(engine_state, line);
        let mut parses = lock(&self.0.parses);
        parses.truncate(PARSES_KEPT - 1);
        parses.push_front(HighlightCache {
            line: line.to_string(),
            engine,
            parsed: parsed.clone(),
        });
        parsed
    }

    /// The `PATH` of the prompt. What converting it prints is held for the line editor to show
    /// above the prompt, not written over it.
    pub(crate) fn path(&self, engine_state: &EngineState, stack: &Arc<Stack>) -> Option<&str> {
        let read = || {
            let mut engine = engine_state.clone();
            engine.set_editor_owned_output(true);
            let stack = Stack::with_parent(stack.clone())
                .reset_out_dest()
                .suppress_output()
                .suppress_stdin()
                .collect_value();
            env::path_str(&engine, &stack, Span::unknown()).ok()
        };
        self.0.path.get_or_init(read).as_deref()
    }

    /// Whether `program` is on the `PATH`, as found within the last [`PROGRAM_LIFETIME`].
    pub(crate) fn resolves(
        &self,
        engine_state: &EngineState,
        stack: &Arc<Stack>,
        program: &str,
    ) -> bool {
        if let Some((at, resolved)) = lock(&self.0.programs).get(program)
            && at.elapsed() < PROGRAM_LIFETIME
        {
            return *resolved;
        }
        let path = self.path(engine_state, stack);
        let resolved = external_is_resolved(engine_state, stack, program, path);
        lock(&self.0.programs).insert(program.into(), (Instant::now(), resolved));
        resolved
    }
}

#[cfg(test)]
impl LineParseCache {
    pub(crate) fn holds(&self, line: &str) -> bool {
        lock(&self.0.parses).iter().any(|cache| cache.line == line)
    }
}

pub struct NuHighlighter {
    pub engine_state: Arc<EngineState>,
    pub stack: Arc<Stack>,
    cache: LineParseCache,
    /// Where the completion modules come from that a line is read with once it names them.
    on_demand: Option<Arc<OnDemand>>,
    /// What finds the words at fault, and the style they are marked in.
    faults: Option<(Faults, Style)>,
}

impl NuHighlighter {
    pub fn new(engine_state: Arc<EngineState>, stack: Arc<Stack>) -> Self {
        Self {
            engine_state,
            stack,
            cache: LineParseCache::default(),
            on_demand: None,
            faults: None,
        }
    }

    /// Read each line with the completion modules it names, from `on_demand`, once they land.
    #[must_use]
    pub(crate) fn loading_on_demand(mut self, on_demand: Arc<OnDemand>) -> Self {
        self.on_demand = Some(on_demand);
        self
    }

    /// Mark the words that the status line says something is wrong with.
    #[must_use]
    pub(crate) fn marking(mut self, faults: Option<(Faults, Style)>) -> Self {
        self.faults = faults;
        self
    }

    /// The parse cache this highlighter fills, to share with the status line and
    /// the completer.
    pub(crate) fn parse_cache(&self) -> LineParseCache {
        self.cache.clone()
    }
}

impl Highlighter for NuHighlighter {
    fn highlight(&self, line: &str, cursor: usize) -> StyledText {
        let (engine_state, parsed) = self.parsed_line(line);
        let config = self.stack.get_config(&engine_state);
        let mut text = style_parsed(line, cursor, true, &parsed, &config, |program| {
            self.cache.resolves(&engine_state, &self.stack, program)
        })
        .text;
        if let Some((faults, style)) = &self.faults
            && !line.trim().is_empty()
            && let pos = line.floor_char_boundary(cursor)
            && let Some(fault) = faults.at(&engine_state, line, pos)
            && let Some(at) = fault.span.within_text(parsed.global_span_offset)
            // What is wrong with more than a word is said, and not painted over all of it.
            && (line.get(at.start..at.end)).is_some_and(|word| !word.contains(char::is_whitespace))
        {
            text.style_range(at.start, at.end, *style);
        }
        text
    }

    fn should_expand_abbr(&self, line: &str, cursor: usize, context: AbbrExpandContext) -> bool {
        match context {
            AbbrExpandContext::WordAbbreviation => {
                let (_, parsed) = self.parsed_line(line);
                let global_cursor = cursor + parsed.global_span_offset;
                !parsed.shapes.iter().any(|(span, shape)| {
                    span.contains(global_cursor)
                        && matches!(
                            shape,
                            FlatShape::String
                                | FlatShape::RawString
                                | FlatShape::StringInterpolation
                                | FlatShape::ExternalArg
                        )
                })
            }
            AbbrExpandContext::BangExpansion => {
                // Use the lexer on the prefix before `cursor` rather than `FlatShape`, because
                // bareword args to internal commands parse as `FlatShape::String`/`GlobPattern`
                // while quoted external args parse as `FlatShape::ExternalArg`, and neither
                // unclosed quotes nor comments produce reliable shapes. Note that reedline's
                // `parse_bang_command` only asks about the first `!` marker on the line, so a
                // later bare `!$` after a quoted `!!` won't expand until reedline scans past
                // rejected markers.
                let prefix = &line[..line.floor_char_boundary(cursor.min(line.len()))];
                string_or_comment_at_end(prefix).is_none()
            }
        }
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

impl NuHighlighter {
    /// The engine state `line` is read with, and its parse.
    fn parsed_line(&self, line: &str) -> (Arc<EngineState>, ParsedHighlight) {
        let engine_state =
            with_modules(self.on_demand.as_ref(), &self.engine_state, line, Wait::No);
        let parsed = self.cache.parsed(&engine_state, line);
        (engine_state, parsed)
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

    let mut earliest = Vec::with_capacity(wanted.len());
    let mut candidate_index = 0;
    for wanted_close in &wanted {
        let (matched_index, (position, _)) = candidate_closes
            .iter()
            .enumerate()
            .skip(candidate_index)
            .find(|(_, (_, close))| close == wanted_close)?;
        earliest.push(*position);
        candidate_index = matched_index + 1;
    }

    let mut latest = vec![0; wanted.len()];
    let mut candidate_index = candidate_closes.len();
    for (wanted_index, wanted_close) in wanted.iter().enumerate().rev() {
        let (matched_index, (position, _)) = candidate_closes[..candidate_index]
            .iter()
            .enumerate()
            .rev()
            .find(|(_, (_, close))| close == wanted_close)?;
        latest[wanted_index] = *position;
        candidate_index = matched_index;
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

/// Highlights `line`, which is not being edited: what is wrong in it is painted so.
pub(crate) fn highlight_syntax(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    cursor: usize,
) -> HighlightResult {
    let parsed = parse_highlight_line(engine_state, line);
    let config = stack.get_config(engine_state);
    let path = OnceLock::new();
    style_parsed(line, cursor, false, &parsed, &config, |program| {
        let path = path.get_or_init(|| env::path_str(engine_state, stack, Span::unknown()).ok());
        external_is_resolved(engine_state, stack, program, path.as_deref())
    })
}

fn parse_highlight_line(engine_state: &EngineState, line: &str) -> ParsedHighlight {
    trace!("highlighting: {line}");

    let mut working_set = StateWorkingSet::for_editing(engine_state);
    // Color `use` without parse-time-loading modules (the `d` hitch on `use std`).
    working_set.skip_module_load = true;
    let block = parse(&mut working_set, None, line.as_bytes(), false);
    let flattened = flatten_block_with_externs(&working_set, &block);
    let global_span_offset = engine_state.next_span_start();
    let layout = Layout::new(&working_set, &block, &flattened, line, global_span_offset);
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

/// Styles `line` as it was `parsed`, with the bracket at `cursor` and its pair marked. While it is
/// `editing`, the word being typed is not wrong yet.
fn style_parsed(
    line: &str,
    cursor: usize,
    editing: bool,
    parsed: &ParsedHighlight,
    config: &Config,
    resolves: impl Fn(&str) -> bool,
) -> HighlightResult {
    let segments = &parsed.layout.segments;
    let mut result = HighlightResult::default();
    result.text.buffer.reserve(segments.len() + 4);
    let marks = parsed.layout.matching(cursor);
    let global_span_offset = parsed.global_span_offset;

    // A redirect without a target keeps its own color, so no garbage shape marks it.
    let line_span = Span::new(global_span_offset, global_span_offset + line.len());
    result.found_garbage = parsed.errors.iter().find_map(|err| match err {
        ParseError::Expected("redirection target", span) if line_span.contains_span(*span) => {
            Some(Span::new(
                span.start - global_span_offset,
                span.end - global_span_offset,
            ))
        }
        _ => None,
    });

    for segment in segments {
        let (start, end) = (segment.range.start, segment.range.end);
        let key = match &segment.paint {
            Paint::Plain => None,
            // Highlighting externals has a config point because of concerns that using which to resolve
            // externals may slow down things too much.
            Paint::Program(program) if config.highlight_resolved_externals && resolves(program) => {
                Some("shape_external_resolved")
            }
            Paint::Program(_) => Some("shape_external"),
            Paint::Key("shape_garbage") => {
                result
                    .found_garbage
                    .get_or_insert_with(|| Span::new(start, end));
                let typed = (start..=end).contains(&cursor)
                    || (cursor > end && line[end..].trim().is_empty());
                if editing && typed {
                    started_as(&line[start..end])
                } else {
                    Some("shape_garbage")
                }
            }
            Paint::Key(key) => Some(*key),
        };
        let style = key.map_or_else(Style::new, |key| get_shape_color(key, config));
        let mut from = start;
        for mark in marks
            .into_iter()
            .flatten()
            .filter(|at| segment.range.contains(at))
        {
            push_line_slice(&mut result.text, style, line, from, mark);
            let marked = get_matching_brackets_style(style, config);
            push_line_slice(&mut result.text, marked, line, mark, mark + 1);
            from = mark + 1;
        }
        push_line_slice(&mut result.text, style, line, from, end);
    }

    result
}

/// What `text` looks like it becomes, by how it starts.
fn started_as(text: &str) -> Option<&'static str> {
    Some(match text.chars().next()? {
        '$' => "shape_variable",
        '"' | '\'' | '`' => "shape_string",
        '(' => "shape_block",
        '[' => "shape_list",
        '{' => "shape_record",
        '+' | '-' | '*' | '/' | '=' | '<' | '>' | '!' | '%' | '^' | '&' | '|' | '~' => {
            "shape_operator"
        }
        _ => return None,
    })
}

fn push_line_slice(out: &mut StyledText, style: Style, line: &str, start: usize, end: usize) {
    if start < end && end <= line.len() {
        out.push((style, line[start..end].to_string()));
    }
}

/// Whether `program` is found in the directories of `path`.
fn external_is_resolved(
    engine_state: &EngineState,
    stack: &Stack,
    program: &str,
    path: Option<&str>,
) -> bool {
    match engine_state.cwd(Some(stack)) {
        Ok(cwd) => which::which_in(program, path, cwd).is_ok(),
        Err(_) => {
            which::which_in_global(program, path).is_ok_and(|mut found| found.next().is_some())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Faults, NuHighlighter, StringOrComment, candidate_closer_offsets, highlight_syntax,
        is_escaped_quote, is_quote_in_code, should_insert_pair, string_or_comment_at_end,
        unique_ordered_matches,
    };
    use nu_ansi_term::Style;
    use nu_color_config::get_shape_color;
    use nu_protocol::{
        AutoPair, AutoPairsAlso, AutoPairsConfig, Config, Span,
        engine::{EngineState, Stack, StateWorkingSet},
    };
    use reedline::{AbbrExpandContext, AutoPairs, EditCommand, Highlighter, Reedline};
    use rstest::rstest;
    use std::sync::Arc;

    fn make_highlighter() -> NuHighlighter {
        NuHighlighter::new(Arc::new(EngineState::new()), Arc::new(Stack::new()))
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
    // unquoted arguments allow expansion
    #[case("bash -c !!", 8, true)]
    #[case("bash -c !!", 9, true)]
    #[case("bash -c !ls", 9, true)]
    #[case("echo !$", 5, true)]
    #[case("echo foo&bar !!", 13, true)]
    #[case("echo \"a\" !!", 9, true)]
    #[case("ls `a` !!", 7, true)]
    #[case("ls `a\\` !!", 8, true)]
    #[case("echo 'a\\' !!", 10, true)]
    #[case("echo \"a\\\\\" !!", 11, true)]
    #[case("echo foo#bar !!", 13, true)]
    #[case("# comment\n!!", 10, true)]
    // backtick-quoted strings and external args suppress expansion
    #[case("ls `test & test !! test.txt`", 16, false)]
    #[case("ls `a` `b !!`", 10, false)]
    // single, double, and raw strings suppress expansion
    #[case("print 'a !! b'", 9, false)]
    #[case("print \"a !! b\"", 9, false)]
    #[case("print r#'a !! b'#", 11, false)]
    #[case("print r##'a '# !! b'##", 15, false)]
    #[case("echo --flag=\"a !! b\"", 15, false)]
    #[case("echo --flag=`a !! b`", 15, false)]
    #[case("echo \"a\\\" !! \"", 10, false)]
    // string interpolation: literal segments suppress expansion, subexpressions allow it
    #[case("$\"a !! b\"", 4, false)]
    #[case("$'a !! b'", 4, false)]
    #[case("$\"a (1) !! b\"", 8, false)]
    #[case("$\"a \\( !! b\"", 7, false)]
    #[case("$\"a (!!) b\"", 5, true)]
    #[case("$\"a (echo !!) b\"", 10, true)]
    #[case("$'a (echo !!) b'", 10, true)]
    #[case("$\"a (echo '!!') b\"", 11, false)]
    #[case("$\"a (echo `!!`) b\"", 11, false)]
    #[case("$\"a (echo \"!!\") b\"", 11, false)]
    #[case("$\"a (echo r#'!!'#) b\"", 13, false)]
    #[case("$\"a (echo # !!\n) b\"", 12, false)]
    #[case("$\"a ($\"b !! c\") d\"", 9, false)]
    #[case("$\"a ($\"b (!!) c\") d\"", 10, true)]
    // comments suppress expansion
    #[case("echo foo # !!", 11, false)]
    #[case("def f [] {\n  # !!", 15, false)]
    // non-char-boundary and out-of-bounds cursors do not panic
    #[case("\"🎉 !!\"", 2, false)]
    #[case("\"foo !!", 100, false)]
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
        let auto_pairs = AutoPairs::new(config.auto_pairs.pairs.iter().map(|p| (p.open, p.close)));
        let mut engine_state = EngineState::new();
        engine_state.set_config(config);
        let h = NuHighlighter::new(Arc::new(engine_state), Arc::new(Stack::new()));
        let mut line_editor = Reedline::create()
            .with_highlighter(Box::new(h))
            .with_auto_pairs(auto_pairs);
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
        let config = Config::default();
        let auto_pairs = AutoPairs::new(config.auto_pairs.pairs.iter().map(|p| (p.open, p.close)));
        let mut engine_state = EngineState::new();
        engine_state.set_config(config);
        let h = NuHighlighter::new(Arc::new(engine_state), Arc::new(Stack::new()));
        let mut line_editor = Reedline::create()
            .with_highlighter(Box::new(h))
            .with_auto_pairs(auto_pairs);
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

    fn closer_offsets(line: &str, cursor: usize, hint: &str, closers: &str) -> Option<Vec<usize>> {
        candidate_closer_offsets(
            line,
            cursor,
            hint,
            closers,
            &AutoPairsConfig::default().pairs,
        )
    }

    #[test]
    fn candidate_pair_mapping_ignores_string_delimiters() {
        let hint = r#"")")"#;
        let offsets = closer_offsets("f()", 2, hint, ")")
            .expect("the existing closer maps to the outer call");

        assert_eq!(offsets, vec![3]);
        assert_ne!(offsets[0], 1);
        assert_eq!(hint.as_bytes()[offsets[0]], b')');

        let offsets = closer_offsets(r#"f(")"#, 3, r#")")"#, ")")
            .expect("an incomplete source string still maps through the candidate opener");
        assert_eq!(offsets, vec![2]);
    }

    #[test]
    fn nested_tail_closers_map_in_order() {
        let offsets =
            closer_offsets("f(())", 3, "x))", "))").expect("both nested closers map in order");
        assert_eq!(offsets, vec![1, 2]);
    }

    #[test]
    fn quote_tail_closers_map_to_candidate_quotes() {
        let cases = [
            (r#"echo "hel""#, 9, r#"lo""#, r#"""#),
            ("echo 'hel'", 9, "lo'", "'"),
            ("echo `hel`", 9, "lo`", "`"),
        ];

        for (source, cursor, hint, closers) in cases {
            let offsets = closer_offsets(source, cursor, hint, closers)
                .expect("the candidate's quote opener identifies its closer");

            assert_eq!(offsets, vec![2], "candidate: {source}{hint}");
        }
    }

    #[test]
    fn escaped_quote_is_not_a_candidate_quote_closer() {
        let source = r#"echo "hel\"""#;
        let offsets = closer_offsets(source, 11, r#"lo""#, r#"""#)
            .expect("the final unescaped quote closes the candidate string");

        assert_eq!(offsets, vec![2]);
        assert_eq!(source.as_bytes()[10], b'"');
    }

    #[test]
    fn quote_and_outer_bracket_tail_closers_map_in_order() {
        let offsets = closer_offsets(r#"f("hel")"#, 6, r#"lo")"#, r#"")"#)
            .expect("the quote and outer paren each have a unique candidate pair");

        assert_eq!(offsets, vec![2, 3]);
    }

    #[test]
    fn interpolation_array_and_record_closers_map_in_order() {
        let offsets = closer_offsets(r#"echo $"([1])""#, 10, r#" 2] | length)""#, r#"])""#)
            .expect("the candidate maps the array, interpolation, and string closers");
        assert_eq!(offsets, vec![2, 12, 13]);

        let offsets = closer_offsets(
            r#"echo $"([{x: 1}])""#,
            14,
            r#", y: 2}] | length)""#,
            r#"}])""#,
        )
        .expect("the candidate maps record, array, interpolation, and string closers");
        assert_eq!(offsets, vec![6, 7, 17, 18]);
    }

    #[test]
    fn interpolation_fake_closers_and_mismatches_are_safe() {
        let offsets = closer_offsets(r#"echo $"([])""#, 9, r#"")]} ", 1] | length)""#, r#"])""#)
            .expect("closers inside the interpolation string do not match the source tail");
        assert_eq!(offsets, vec![9, 19, 20]);

        let offsets = closer_offsets(r#"echo $"([1])""#, 10, r#"} | length)""#, r#"])""#);
        assert!(offsets.is_none());
    }

    #[test]
    fn matching_rejects_non_unique_and_multibyte_closers() {
        assert!(unique_ordered_matches(")", &[(4, ')'), (5, ')')]).is_none());
        assert!(unique_ordered_matches("🎉", &[(4, '🎉')]).is_none());
    }

    #[test]
    fn closer_offsets_require_a_configured_pair() {
        let pairs: [AutoPair; 1] = ["()".parse().unwrap()];
        assert_eq!(
            candidate_closer_offsets("f()", 2, r#"")")"#, ")", &pairs),
            Some(vec![3])
        );
        assert!(candidate_closer_offsets("f()", 2, "x)", ")", &[]).is_none());
        assert!(candidate_closer_offsets(r#"echo "hel""#, 9, r#"lo""#, r#"""#, &pairs).is_none());
    }

    #[test]
    fn highlighter_hint_closer_offsets_use_the_configured_pairs() {
        let mut config = Config::default();
        config.auto_pairs.pairs = vec!["()".parse().unwrap()];
        let mut engine_state = EngineState::new();
        engine_state.set_config(config);
        let h = NuHighlighter::new(Arc::new(engine_state), Arc::new(Stack::new()));

        assert_eq!(h.hint_closer_offsets("f()", 2, "x)", ")"), Some(vec![1]));
        assert_eq!(h.hint_closer_offsets("[]", 1, "x]", "]"), None);

        let h = NuHighlighter::new(Arc::new(EngineState::new()), Arc::new(Stack::new()));
        assert_eq!(h.hint_closer_offsets("[]", 1, "x]", "]"), Some(vec![1]));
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

    /// A highlighter of a shell that has read `source`.
    fn shell_with(source: &str) -> NuHighlighter {
        static SHELL: std::sync::LazyLock<EngineState> = std::sync::LazyLock::new(|| {
            let context = nu_cmd_lang::create_default_context();
            crate::add_cli_context(nu_command::add_shell_command_context(context))
        });
        let mut engine_state = SHELL.clone();
        let mut working_set = StateWorkingSet::new(&engine_state);
        nu_parser::parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{:?}",
            working_set.parse_errors
        );
        let delta = working_set.render();
        engine_state.merge_delta(delta).expect("merge");
        NuHighlighter::new(Arc::new(engine_state), Arc::new(Stack::new()))
    }

    /// The style of each byte of `line` painted with the cursor at `cursor`.
    fn styles(h: &NuHighlighter, line: &str, cursor: usize) -> Vec<Style> {
        let painted = h.highlight(line, cursor);
        assert_eq!(painted.raw_string(), line, "the whole line is painted");
        let of_part = |(style, text): (Style, String)| std::iter::repeat_n(style, text.len());
        painted.buffer.into_iter().flat_map(of_part).collect()
    }

    /// The word the status line says something is wrong with is marked in the line, and one that is
    /// still being typed is not.
    #[rstest]
    #[case("ls | where sizes == a ", Some("sizes"))]
    #[case("ls | where size > 1kb", None)]
    #[case("definitely-missing-cmd a", Some("definitely-missing-cmd"))]
    #[case("definitely-missing-cmd", None)]
    fn the_word_at_fault_is_marked(#[case] line: &str, #[case] at_fault: Option<&str>) {
        let wrong = Style::new().on(nu_ansi_term::Color::Red);
        let h = shell_with("");
        let faults = Faults::new(h.engine_state.clone(), h.stack.clone(), h.parse_cache());
        let h = h.marking(Some((faults, wrong)));
        let marked: String = std::iter::zip(line.chars(), styles(&h, line, line.len()))
            .filter_map(|(c, style)| (style == wrong).then_some(c))
            .collect();
        assert_eq!(marked, at_fault.unwrap_or_default(), "{line:?}");
    }

    fn style(key: &str) -> Style {
        get_shape_color(key, &Config::default())
    }

    /// Checks `parts`, the parts of `line` that follow one another in it, each with the key of the
    /// style it is painted in.
    fn assert_painted(h: &NuHighlighter, line: &str, parts: &[(&str, &str)]) {
        let styles = styles(h, line, line.len());
        let mut from = 0;
        for (part, key) in parts {
            let at = from + line[from..].find(part).expect("the part follows");
            from = at + part.len();
            let want = vec![style(key); part.len()];
            assert_eq!(styles[at..from], want, "{part:?} in {line:?}");
        }
    }

    #[rstest]
    #[case("10kb", &[("10kb", "shape_filesize")])]
    #[case("5min", &[("5min", "shape_duration")])]
    #[case("1..2..10", &[("1", "shape_int"), ("..", "shape_range"), ("2", "shape_int"),
        ("..", "shape_range"), ("10", "shape_int")])]
    #[case("$env.PATH.0", &[("$env", "shape_variable"), ("PATH", "shape_cell_path"),
        ("0", "shape_cell_path")])]
    #[case("ls | get name", &[("ls", "shape_internalcall"), ("name", "shape_cell_path")])]
    #[case("ls | where size > 1", &[("size", "shape_cell_path"), ("1", "shape_int")])]
    #[case("def f [a: oneof<int, string>, b?: int = 5, --flag(-f): bool = true] { }", &[
        ("a:", "shape_signature"), ("oneof", "shape_type"), ("<", "shape_operator"),
        ("int", "shape_type"), (",", "shape_operator"), ("string", "shape_type"),
        (">", "shape_operator"), (", b", "shape_signature"), ("?", "shape_operator"),
        ("int", "shape_type"), ("=", "shape_operator"), ("5", "shape_int"),
        ("--flag", "shape_flag"), ("-f", "shape_flag"), ("true", "shape_bool")])]
    #[case("def f [r: record<name: string, size: int>] { }", &[
        ("name", "shape_signature"), ("string", "shape_type"), ("size", "shape_signature"),
        ("int", "shape_type")])]
    #[case(r#"extern tool [--[no-]track(-t), "-c:<s: string@[v a]>": string, host: string@hosts]"#,
        &[("[no-]", "shape_operator"), ("track", "shape_flag"), ("-t", "shape_flag"),
        ("\"-c:", "shape_flag"), ("string", "shape_type"), (">", "shape_operator"),
        ("\"", "shape_flag"), (": ", "shape_signature"), ("string", "shape_type"), ("host:", "shape_signature"), ("@", "shape_operator"),
        ("hosts", "shape_keyword")])]
    #[case(r#"type target = [(user: string "@")? host: string] | ["." local: string]"#, &[
        ("string", "shape_type"), ("\"@\"", "shape_string"), ("?", "shape_operator"),
        ("|", "shape_pipe"), ("\".\"", "shape_string")])]
    fn parts_of_a_word_have_their_own_styles(#[case] line: &str, #[case] parts: &[(&str, &str)]) {
        assert_painted(&shell_with(""), line, parts);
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

    #[rstest]
    #[case("tmux new-window -F '#{?#{==:#{pane_current_command},vim},a,b}' -t work:2.1", &[
        ("-F", "shape_flag"), ("'", "shape_externalarg"), ("#{?", "shape_operator"),
        ("pane_current_command", "shape_string"), (",", "shape_operator"),
        ("a", "shape_externalarg"), (",", "shape_operator"), ("b", "shape_externalarg"),
        ("}", "shape_operator"), ("-t", "shape_flag"), ("work", "shape_string"),
        (":", "shape_operator"), ("2", "shape_string"), (".", "shape_operator"),
        ("1", "shape_string")])]
    #[case("tmux new-window -F '#{?#{==:#{pane_cur", &[
        ("#{?", "shape_operator"), ("pane_cur", "shape_string")])]
    #[case("ssh bob@host:22", &[
        ("bob", "shape_string"), ("@", "shape_operator"), ("22", "shape_int")])]
    #[case("sudo find . '(' -name '*.tmp' -o -type f ')' -exec rm '{}' +", &[
        ("find", "shape_external"), ("-name", "shape_flag"), ("*.tmp", "shape_filepath"),
        ("-o", "shape_flag"), ("rm", "shape_external"), ("+", "shape_operator")])]
    fn a_declared_call_is_painted_as_its_declaration_reads_it(
        #[case] line: &str,
        #[case] parts: &[(&str, &str)],
    ) {
        // The wrappers nu_scripts declares hand the rest of the line to their command.
        let wrappers = include_str!("../../../tests/fixtures/wrappers.nu");
        let h = shell_with(&format!("{DECLARED}\n{wrappers}"));
        assert_painted(&h, line, parts);
        for (end, _) in line.char_indices() {
            styles(&h, &line[..end], end);
        }
    }

    /// A call that would take more to read than a key press is to wait for is painted by the
    /// types of its parameters alone, the first of its words as the last.
    #[test]
    fn a_declared_call_that_takes_too_much_to_read_is_not_painted_by_halves() {
        let h = shell_with(DECLARED);
        for (terms, name, value) in [
            (8, "shape_flag", "shape_string"),
            (1000, "shape_globpattern", "shape_globpattern"),
        ] {
            let line = format!("find .{} -name x", " -type l".repeat(terms));
            assert_painted(&h, &line, &[("-type", name), ("l", value), ("-name", name)]);
        }
    }

    #[test]
    fn painting_runs_no_completer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("ran");
        let completer = format!(
            "def tmux-variables [] {{ touch '{}'; [pane_id] }}",
            marker.to_string_lossy()
        );
        let h = shell_with(&DECLARED.replace("def tmux-variables [] { [] }", &completer));
        let line = "tmux new-window -F '#{pane_id}'";
        assert_painted(&h, line, &[("pane_id", "shape_string")]);
        assert!(!marker.exists());
    }

    #[rstest]
    #[case("if true { 1 } else { 2 }", 23, &[19, 23])]
    #[case("if true { 1 } else { 2 }", 19, &[19, 23])]
    #[case("let x = 1; match $x { 1 => 2 }", 20, &[20, 29])]
    #[case("let a = ()", 8, &[8, 9])]
    #[case("(1 + 2) | math abs", 7, &[0, 6])]
    #[case("[1, [2], 3]", 0, &[0, 10])]
    #[case("[1, [2], 3]", 4, &[4, 6])]
    #[case("echo \"(\" (1)", 9, &[9, 11])]
    #[case("(1) # (", 0, &[0, 2])]
    #[case("def f [a: int] { }", 6, &[6, 13])]
    #[case("^find . '(' -name x ')'", 9, &[9, 21])]
    #[case("tmux new-window -F '#{?#{pane_id},a,b}'", 21, &[21, 37])]
    #[case("tmux new-window -F '#{?#{pane_id},a,b}'", 24, &[24, 32])]
    // nothing to match, or no bracket at the cursor
    #[case("(1 + 2", 0, &[])]
    #[case("(1 + 2]", 0, &[])]
    #[case("(1 + 2)", 3, &[])]
    #[case("1 + (2)", 0, &[])]
    fn the_bracket_at_the_cursor_and_its_pair_are_marked(
        #[case] line: &str,
        #[case] cursor: usize,
        #[case] marked: &[usize],
    ) {
        let styles = styles(&shell_with(DECLARED), line, cursor);
        let underlined: Vec<_> = (0..line.len())
            .filter(|&at| styles[at].is_underline)
            .collect();
        assert_eq!(underlined, marked);
    }

    #[test]
    fn a_word_being_typed_is_not_garbage_yet() {
        let h = shell_with("");
        let garbage = style("shape_garbage");
        for (line, cursor, wrong) in [
            ("echo $e", 7, false),
            ("echo $e", 6, false),
            ("1 + ", 4, false),
            ("$", 1, false),
            ("echo $e", 2, true),
            ("echo $e | ls", 8, true),
            ("echo $e | ls", 12, true),
        ] {
            let found = styles(&h, line, cursor).contains(&garbage);
            assert_eq!(found, wrong, "{line:?} at {cursor}");
        }
        assert_painted(&h, "echo $e", &[("$e", "shape_variable")]);

        let settled = highlight_syntax(&h.engine_state, &h.stack, "echo $e", 7);
        assert_eq!(settled.found_garbage, Some(Span::new(5, 7)));
        let last = settled.text.buffer.last().cloned();
        assert_eq!(last, Some((garbage, "$e".into())));
    }
}
