use log::trace;
use nu_ansi_term::Style;
use nu_color_config::{get_matching_brackets_style, get_shape_color};
use nu_engine::env;
use nu_parser::{FlatShape, TokenContents, flatten_block, lex, lex_with_delimiter_pairs, parse};
use nu_protocol::{
    AutoPair, AutoPairsConfig, BlockId, ParseError, Span,
    ast::{Block, Expr, Expression, PipelineRedirection, RecordItem},
    engine::{EngineState, Stack, StateDelta, StateWorkingSet},
};
use reedline::{AbbrExpandContext, AutoPairAction, AutoPairContext, Highlighter, StyledText};
use std::{
    borrow::Cow,
    ffi::OsStr,
    sync::{Arc, Mutex, OnceLock},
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

/// The last parse of the line being edited, shared by the highlighter and the
/// status line so a keystroke parses the line once.
#[derive(Clone, Default)]
pub(crate) struct LineParseCache(Arc<Mutex<Option<HighlightCache>>>);

impl LineParseCache {
    /// The parse of `line`, from the cache when the last one was of the same
    /// line against the same engine state.
    pub(crate) fn parsed(&self, engine_state: &EngineState, line: &str) -> ParsedHighlight {
        let engine = HighlightEngineKey::of(engine_state);
        {
            let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cache) = guard.as_ref()
                && cache.line == line
                && cache.engine == engine
            {
                return cache.parsed.clone();
            }
        }

        let parsed = parse_highlight_line(engine_state, line);
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(HighlightCache {
            line: line.to_string(),
            engine,
            parsed: parsed.clone(),
        });
        parsed
    }
}

pub struct NuHighlighter {
    pub engine_state: Arc<EngineState>,
    pub stack: Arc<Stack>,
    cache: LineParseCache,
    resolved_path: OnceLock<Option<String>>,
}

impl NuHighlighter {
    pub fn new(engine_state: Arc<EngineState>, stack: Arc<Stack>) -> Self {
        Self {
            engine_state,
            stack,
            cache: LineParseCache::default(),
            resolved_path: OnceLock::new(),
        }
    }

    /// The parse cache this highlighter fills, to share with the status line.
    pub(crate) fn parse_cache(&self) -> LineParseCache {
        self.cache.clone()
    }
}

impl Highlighter for NuHighlighter {
    fn highlight(&self, line: &str, cursor: usize) -> StyledText {
        let parsed = self.parsed_line(line);
        style_parsed(
            &self.engine_state,
            &self.stack,
            line,
            cursor,
            &parsed,
            &self.resolved_path,
            || {
                let mut engine = (*self.engine_state).clone();
                engine.set_editor_owned_output(true);
                let stack = Stack::with_parent(self.stack.clone())
                    .reset_out_dest()
                    .suppress_output()
                    .suppress_stdin()
                    .collect_value();
                env::path_str(&engine, &stack, Span::unknown()).ok()
            },
        )
        .text
    }

    fn should_expand_abbr(&self, line: &str, cursor: usize, context: AbbrExpandContext) -> bool {
        match context {
            AbbrExpandContext::WordAbbreviation => {
                let parsed = self.parsed_line(line);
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
    fn parsed_line(&self, line: &str) -> ParsedHighlight {
        self.cache.parsed(&self.engine_state, line)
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

pub(crate) fn highlight_syntax(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    cursor: usize,
) -> HighlightResult {
    let parsed = parse_highlight_line(engine_state, line);
    let resolved_path = OnceLock::new();
    style_parsed(
        engine_state,
        stack,
        line,
        cursor,
        &parsed,
        &resolved_path,
        || env::path_str(engine_state, stack, Span::unknown()).ok(),
    )
}

fn parse_highlight_line(engine_state: &EngineState, line: &str) -> ParsedHighlight {
    trace!("highlighting: {line}");

    let mut working_set = StateWorkingSet::new(engine_state);
    // Color `use` without parse-time-loading modules (the `d` hitch on `use std`).
    working_set.skip_module_load = true;
    let block = parse(&mut working_set, None, line.as_bytes(), false);
    // TODO: Traverse::flat_map based highlighting?
    let shapes = flatten_block(&working_set, &block);
    ParsedHighlight {
        block,
        errors: working_set.parse_errors.into(),
        skipped_module_load: working_set.skipped_module_load,
        delta: Arc::new(working_set.delta),
        shapes: Arc::new(shapes),
        global_span_offset: engine_state.next_span_start(),
    }
}

fn style_parsed(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    cursor: usize,
    parsed: &ParsedHighlight,
    resolved_path: &OnceLock<Option<String>>,
    resolve_path: impl FnOnce() -> Option<String>,
) -> HighlightResult {
    let config = stack.get_config(engine_state);
    let highlight_resolved_externals = config.highlight_resolved_externals;
    let mut resolve_path = Some(resolve_path);
    let global_span_offset = parsed.global_span_offset;
    let shapes = parsed.shapes.as_ref();
    let mut result = HighlightResult::default();
    result.text.buffer.reserve(shapes.len().saturating_mul(2));
    let mut last_seen_span_end = global_span_offset;

    let get_block = |id: BlockId| get_highlight_block(engine_state, &parsed.delta.blocks, id);
    let global_cursor_offset = cursor + global_span_offset;
    let matching_brackets_pos = find_matching_brackets(
        line,
        &get_block,
        &parsed.block,
        global_span_offset,
        global_cursor_offset,
    );

    for (raw_span, flat_shape) in shapes {
        // NOTE: Currently we expand aliases while flattening for tasks such as completion
        // https://github.com/nushell/nushell/issues/16944
        let span = if let FlatShape::External(alias_span) = flat_shape {
            alias_span
        } else {
            raw_span
        };

        if span.end <= last_seen_span_end
            || last_seen_span_end < global_span_offset
            || span.start < global_span_offset
        {
            // We've already output something for this span
            // so just skip this one
            continue;
        }
        if span.start > last_seen_span_end {
            push_line_slice(
                &mut result.text,
                Style::new(),
                line,
                last_seen_span_end - global_span_offset,
                span.start - global_span_offset,
            );
        }

        let token_start = span.start - global_span_offset;
        let token_end = span.end - global_span_offset;

        match flat_shape {
            FlatShape::Garbage => {
                result.found_garbage.get_or_insert_with(|| {
                    Span::new(
                        span.start - global_span_offset,
                        span.end - global_span_offset,
                    )
                });
                push_shaped_slice(
                    &mut result.text,
                    flat_shape,
                    &config,
                    line,
                    token_start,
                    token_end,
                );
            }
            FlatShape::External(_) => {
                // Highlighting externals has a config point because of concerns that using which to resolve
                // externals may slow down things too much.
                let resolved = highlight_resolved_externals && {
                    let paths = resolved_path
                        .get_or_init(|| resolve_path.take().and_then(|f| f()))
                        .as_deref();
                    external_is_resolved(
                        engine_state,
                        stack,
                        line,
                        global_span_offset,
                        *raw_span,
                        paths,
                    )
                };
                let shape = if resolved {
                    &FlatShape::ExternalResolved
                } else {
                    flat_shape
                };
                push_shaped_slice(
                    &mut result.text,
                    shape,
                    &config,
                    line,
                    token_start,
                    token_end,
                );
            }
            FlatShape::List
            | FlatShape::Table
            | FlatShape::Record
            | FlatShape::Block
            | FlatShape::Closure => {
                let spans = split_span_by_highlight_positions(
                    line,
                    *span,
                    &matching_brackets_pos,
                    global_span_offset,
                );
                for (part, highlight) in spans {
                    let mut style = get_shape_color(flat_shape.as_str(), &config);
                    if highlight {
                        style = get_matching_brackets_style(style, &config);
                    }
                    push_line_slice(
                        &mut result.text,
                        style,
                        line,
                        part.start - global_span_offset,
                        part.end - global_span_offset,
                    );
                }
            }
            _ => push_shaped_slice(
                &mut result.text,
                flat_shape,
                &config,
                line,
                token_start,
                token_end,
            ),
        }
        last_seen_span_end = span.end;
    }

    push_line_slice(
        &mut result.text,
        Style::new(),
        line,
        last_seen_span_end - global_span_offset,
        line.len(),
    );

    result
}

fn push_line_slice(out: &mut StyledText, style: Style, line: &str, start: usize, end: usize) {
    if start < end && end <= line.len() {
        out.push((style, line[start..end].to_string()));
    }
}

fn push_shaped_slice(
    out: &mut StyledText,
    shape: &FlatShape,
    config: &nu_protocol::Config,
    line: &str,
    start: usize,
    end: usize,
) {
    push_line_slice(
        out,
        get_shape_color(shape.as_str(), config),
        line,
        start,
        end,
    );
}

fn get_highlight_block<'a>(
    engine_state: &'a EngineState,
    delta_blocks: &'a [Arc<Block>],
    id: BlockId,
) -> &'a Block {
    let n = engine_state.num_blocks();
    if id.get() < n {
        engine_state.get_block(id).as_ref()
    } else {
        delta_blocks
            .get(id.get() - n)
            .expect("internal error: missing highlight block")
            .as_ref()
    }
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
    if span.start >= global_span_offset && end <= line.len() && start <= end {
        Cow::Borrowed(&line[start..end])
    } else {
        String::from_utf8_lossy(engine_state.get_span_contents(span))
    }
}

fn external_is_resolved(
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

fn split_span_by_highlight_positions(
    line: &str,
    span: Span,
    highlight_positions: &[usize],
    global_span_offset: usize,
) -> Vec<(Span, bool)> {
    let mut start = span.start;
    let mut result: Vec<(Span, bool)> = Vec::new();
    for pos in highlight_positions {
        if start <= *pos && pos < &span.end {
            if start < *pos {
                result.push((Span::new(start, *pos), false));
            }
            let span_str = &line[pos - global_span_offset..span.end - global_span_offset];
            let end = span_str
                .chars()
                .next()
                .map(|c| pos + get_char_length(c))
                .unwrap_or(pos + 1);
            result.push((Span::new(*pos, end), true));
            start = end;
        }
    }
    if start < span.end {
        result.push((Span::new(start, span.end), false));
    }
    result
}

fn find_matching_brackets<'a>(
    line: &str,
    get_block: &dyn Fn(BlockId) -> &'a Block,
    block: &Block,
    global_span_offset: usize,
    global_cursor_offset: usize,
) -> Vec<usize> {
    const BRACKETS: &str = "{}[]()";

    // calculate first bracket position
    let global_end_offset = line.len() + global_span_offset;
    let global_bracket_pos =
        if global_cursor_offset == global_end_offset && global_end_offset > global_span_offset {
            // cursor is at the end of a non-empty string -- find block end at the previous position
            if let Some(last_char) = line.chars().last() {
                global_cursor_offset - get_char_length(last_char)
            } else {
                global_cursor_offset
            }
        } else {
            // cursor is in the middle of a string -- find block end at the current position
            global_cursor_offset
        };

    // check that position contains bracket
    let match_idx = global_bracket_pos - global_span_offset;
    if match_idx >= line.len()
        || !BRACKETS.contains(get_char_at_index(line, match_idx).unwrap_or_default())
    {
        return Vec::new();
    }

    // find matching bracket by finding matching block end
    let matching_block_end = find_matching_block_end_in_block(
        line,
        get_block,
        block,
        global_span_offset,
        global_bracket_pos,
    );
    if let Some(pos) = matching_block_end {
        let matching_idx = pos - global_span_offset;
        if BRACKETS.contains(get_char_at_index(line, matching_idx).unwrap_or_default()) {
            return if global_bracket_pos < pos {
                vec![global_bracket_pos, pos]
            } else {
                vec![pos, global_bracket_pos]
            };
        }
    }
    Vec::new()
}

fn find_matching_block_end_in_block<'a>(
    line: &str,
    get_block: &dyn Fn(BlockId) -> &'a Block,
    block: &Block,
    global_span_offset: usize,
    global_cursor_offset: usize,
) -> Option<usize> {
    for p in &block.pipelines {
        for e in &p.elements {
            if e.expr.span.contains(global_cursor_offset)
                && let Some(pos) = find_matching_block_end_in_expr(
                    line,
                    get_block,
                    &e.expr,
                    global_span_offset,
                    global_cursor_offset,
                )
            {
                return Some(pos);
            }

            if let Some(redirection) = e.redirection.as_ref() {
                match redirection {
                    PipelineRedirection::Single { target, .. }
                    | PipelineRedirection::Separate { out: target, .. }
                    | PipelineRedirection::Separate { err: target, .. }
                        if target.span().contains(global_cursor_offset) =>
                    {
                        if let Some(pos) = target.expr().and_then(|expr| {
                            find_matching_block_end_in_expr(
                                line,
                                get_block,
                                expr,
                                global_span_offset,
                                global_cursor_offset,
                            )
                        }) {
                            return Some(pos);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    None
}

fn find_matching_block_end_in_expr<'a>(
    line: &str,
    get_block: &dyn Fn(BlockId) -> &'a Block,
    expression: &Expression,
    global_span_offset: usize,
    global_cursor_offset: usize,
) -> Option<usize> {
    if expression.span.contains(global_cursor_offset) && expression.span.start >= global_span_offset
    {
        let expr_first = expression.span.start;
        let span_str = &line
            [expression.span.start - global_span_offset..expression.span.end - global_span_offset];
        let expr_last = span_str
            .chars()
            .last()
            .map(|c| expression.span.end - get_char_length(c))
            .unwrap_or(expression.span.start);

        return match &expression.expr {
            // TODO: Can't these be handled with an `_ => None` branch? Refactor
            Expr::Bool(_) => None,
            Expr::Int(_) => None,
            Expr::Float(_) => None,
            Expr::Binary(_) => None,
            Expr::Range(..) => None,
            Expr::Var(_) => None,
            Expr::VarDecl(_) => None,
            Expr::Pattern(_) => None,
            Expr::AssignmentPattern(_) => None,
            Expr::ExternalCall(..) => None,
            Expr::Operator(_) => None,
            Expr::Keyword(..) => None,
            Expr::ValueWithUnit(..) => None,
            Expr::DateTime(_) => None,
            Expr::Filepath(_, _) => None,
            Expr::Directory(_, _) => None,
            Expr::GlobPattern(_, _) => None,
            Expr::String(_) => None,
            Expr::RawString(_) => None,
            Expr::CellPath(_) => None,
            Expr::ImportPattern(_) => None,
            Expr::Overlay(_) => None,
            Expr::Signature(_) => None,
            Expr::MatchBlock(_) => None,
            Expr::Nothing => None,
            Expr::Garbage => None,

            Expr::AttributeBlock(ab) => ab
                .attributes
                .iter()
                .find_map(|attr| {
                    find_matching_block_end_in_expr(
                        line,
                        get_block,
                        &attr.expr,
                        global_span_offset,
                        global_cursor_offset,
                    )
                })
                .or_else(|| {
                    find_matching_block_end_in_expr(
                        line,
                        get_block,
                        &ab.item,
                        global_span_offset,
                        global_cursor_offset,
                    )
                }),

            Expr::Table(table) => {
                if expr_last == global_cursor_offset {
                    // cursor is at table end
                    Some(expr_first)
                } else if expr_first == global_cursor_offset {
                    // cursor is at table start
                    Some(expr_last)
                } else {
                    // cursor is inside table
                    table
                        .columns
                        .iter()
                        .chain(table.rows.iter().flat_map(AsRef::as_ref))
                        .find_map(|expr| {
                            find_matching_block_end_in_expr(
                                line,
                                get_block,
                                expr,
                                global_span_offset,
                                global_cursor_offset,
                            )
                        })
                }
            }

            Expr::Record(exprs) => {
                if expr_last == global_cursor_offset {
                    // cursor is at record end
                    Some(expr_first)
                } else if expr_first == global_cursor_offset {
                    // cursor is at record start
                    Some(expr_last)
                } else {
                    // cursor is inside record
                    exprs.iter().find_map(|expr| match expr {
                        RecordItem::Pair(k, v) => find_matching_block_end_in_expr(
                            line,
                            get_block,
                            k,
                            global_span_offset,
                            global_cursor_offset,
                        )
                        .or_else(|| {
                            find_matching_block_end_in_expr(
                                line,
                                get_block,
                                v,
                                global_span_offset,
                                global_cursor_offset,
                            )
                        }),
                        RecordItem::Spread(_, record) => find_matching_block_end_in_expr(
                            line,
                            get_block,
                            record,
                            global_span_offset,
                            global_cursor_offset,
                        ),
                    })
                }
            }

            Expr::Call(call) => call.arguments.iter().find_map(|arg| {
                arg.expr().and_then(|expr| {
                    find_matching_block_end_in_expr(
                        line,
                        get_block,
                        expr,
                        global_span_offset,
                        global_cursor_offset,
                    )
                })
            }),

            Expr::FullCellPath(b) => find_matching_block_end_in_expr(
                line,
                get_block,
                &b.head,
                global_span_offset,
                global_cursor_offset,
            ),

            Expr::BinaryOp(lhs, op, rhs) => [lhs, op, rhs].into_iter().find_map(|expr| {
                find_matching_block_end_in_expr(
                    line,
                    get_block,
                    expr,
                    global_span_offset,
                    global_cursor_offset,
                )
            }),

            Expr::UnaryNot(expr) | Expr::UnaryMinus(expr) | Expr::Collect(_, expr) => {
                find_matching_block_end_in_expr(
                    line,
                    get_block,
                    expr,
                    global_span_offset,
                    global_cursor_offset,
                )
            }

            Expr::Block(block_id)
            | Expr::Closure(block_id)
            | Expr::RowCondition(block_id)
            | Expr::Subexpression(block_id) => {
                if expr_last == global_cursor_offset {
                    // cursor is at block end
                    Some(expr_first)
                } else if expr_first == global_cursor_offset {
                    // cursor is at block start
                    Some(expr_last)
                } else {
                    // cursor is inside block
                    let nested_block = get_block(*block_id);
                    find_matching_block_end_in_block(
                        line,
                        get_block,
                        nested_block,
                        global_span_offset,
                        global_cursor_offset,
                    )
                }
            }

            Expr::StringInterpolation(exprs) | Expr::GlobInterpolation(exprs, _) => {
                exprs.iter().find_map(|expr| {
                    find_matching_block_end_in_expr(
                        line,
                        get_block,
                        expr,
                        global_span_offset,
                        global_cursor_offset,
                    )
                })
            }

            Expr::List(list) => {
                if expr_last == global_cursor_offset {
                    // cursor is at list end
                    Some(expr_first)
                } else if expr_first == global_cursor_offset {
                    // cursor is at list start
                    Some(expr_last)
                } else {
                    list.iter().find_map(|item| {
                        find_matching_block_end_in_expr(
                            line,
                            get_block,
                            item.expr(),
                            global_span_offset,
                            global_cursor_offset,
                        )
                    })
                }
            }
        };
    }
    None
}

fn get_char_at_index(s: &str, index: usize) -> Option<char> {
    s[index..].chars().next()
}

fn get_char_length(c: char) -> usize {
    c.len_utf8()
}

#[cfg(test)]
mod tests {
    use super::{
        NuHighlighter, StringOrComment, candidate_closer_offsets, is_escaped_quote,
        is_quote_in_code, should_insert_pair, string_or_comment_at_end, unique_ordered_matches,
    };
    use nu_protocol::{
        AutoPair, AutoPairsAlso, AutoPairsConfig, Config,
        engine::{EngineState, Stack},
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
    #[case("!$", 0, true)]
    // unquoted arguments allow expansion
    #[case("bash -c !!", 8, true)]
    #[case("bash -c !!", 9, true)]
    #[case("bash -c !ls", 8, true)]
    #[case("bash -c !ls", 9, true)]
    #[case("sudo !!", 5, true)]
    #[case("echo !!", 5, true)]
    #[case("echo !$", 5, true)]
    #[case("echo foo&bar !!", 13, true)]
    #[case("echo \"a\" !!", 9, true)]
    #[case("ls `a` !!", 7, true)]
    #[case("ls `a\\` !!", 8, true)]
    #[case("echo 'a\\' !!", 10, true)]
    #[case("echo \"a\\\\\" !!", 11, true)]
    #[case("echo foo#bar !!", 13, true)]
    #[case("# comment\n!!", 10, true)]
    #[case("echo !! # comment", 5, true)]
    // backtick-quoted strings and external args suppress expansion
    #[case("ls `test & test !! test.txt`", 16, false)]
    #[case("echo `!!`", 6, false)]
    #[case("`!!`", 1, false)]
    #[case("ls `a` `b !!`", 10, false)]
    // single, double, and raw strings suppress expansion
    #[case("print 'a !! b'", 9, false)]
    #[case("print \"a !! b\"", 9, false)]
    #[case("print r#'a !! b'#", 11, false)]
    #[case("print r##'a '# !! b'##", 15, false)]
    #[case("\"!!\"", 1, false)]
    #[case("\"!ls\"", 2, false)]
    #[case("'!!'", 1, false)]
    #[case("r#'!!'#", 3, false)]
    #[case("echo \"hi !!\"", 9, false)]
    #[case("echo --flag=\"a !! b\"", 15, false)]
    #[case("echo --flag=`a !! b`", 15, false)]
    #[case("echo \"a\\\" !! \"", 10, false)]
    #[case("print \"日本語 !!\"", 17, false)]
    #[case("ls `🎉 !!.txt`", 9, false)]
    // string interpolation: literal segments suppress expansion, subexpressions allow it
    #[case("$\"!!\"", 2, false)]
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
    // unclosed quotes suppress expansion while editing
    #[case("ls `foo !! ", 8, false)]
    #[case("\"foo !!", 5, false)]
    #[case("'foo !!", 5, false)]
    #[case("r#'foo !!", 7, false)]
    #[case("$\"foo !!", 6, false)]
    // comments suppress expansion
    #[case("# !!", 2, false)]
    #[case("echo foo # !!", 11, false)]
    #[case("def f [] {\n  # !!", 15, false)]
    // non-char-boundary and out-of-bounds cursors do not panic
    #[case("\"🎉 !!\"", 2, false)]
    #[case("\"foo !!", 100, false)]
    #[case("echo !!", 100, true)]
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
    // internal commands with glob/filepath/string signatures
    #[case("ls `test & test !! test.txt`", 16, false)]
    #[case("open `a !! b.txt`", 8, false)]
    #[case("print 'a !! b'", 9, false)]
    #[case("print \"a !! b\"", 9, false)]
    #[case("print r#'a !! b'#", 11, false)]
    // bareword arguments to internal commands parse as FlatShape::String/GlobPattern but must expand
    #[case("echo !!", 5, true)]
    #[case("echo !$", 5, true)]
    #[case("print !!", 6, true)]
    #[case("ls !!", 3, true)]
    fn test_should_expand_abbr_bang_with_shell_commands(
        #[case] line: &str,
        #[case] cursor: usize,
        #[case] expected: bool,
    ) {
        let engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        let h = NuHighlighter::new(Arc::new(engine_state), Arc::new(Stack::new()));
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
}
