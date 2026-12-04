//! Syntax highlighting of the line being edited.
//!
//! A line is parsed once per edit ([`LineParseCache`]) and laid out once: the flattened shapes of
//! the parse are cut into [`Segment`]s that cover the line exactly, each naming the [`Slot`] whose
//! `$env.config.color_config` style paints it. Everything that depends on the cursor or the
//! configuration is left to the paint, which is a walk over the segments:
//!
//! * the layout refines the shapes the parser flattens coarsely: `10kb` and `5sec` are one
//!   filesize or duration rather than an int next to a string, the members of a cell path are
//!   not strings, the operators of a range are range operators, and a signature is cut into
//!   names, flags, types and the separators between the choices of a `oneof`;
//! * the brackets of the line are paired once per parse, from the pieces of the layout that are
//!   code, so those of a string or a comment are never taken for code, and the pair under the
//!   cursor is found without walking the syntax tree;
//! * a token the parser rejects is only drawn as an error once the cursor has left it, so that
//!   typing `$en` or `1 +` does not flash red on the way to `$env` or `1 + 2`;
//! * the styles of a configuration and the externals resolved on `PATH` are kept between paints.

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
    sync::{Arc, Mutex, MutexGuard},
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

/// How long an external found, or not found, on `PATH` is believed. A program installed in
/// another terminal shows as one within this long of being typed.
const EXTERNAL_LIFETIME: Duration = Duration::from_secs(3);

/// How many externals are remembered before the answers are dropped.
const EXTERNALS_KEPT: usize = 256;

/// Locks `mutex`, taking the data of a poisoned one: a cache holds nothing worth a panic.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Slots: what a piece of the line is painted as.
// ---------------------------------------------------------------------------------------------

/// A style the highlighter paints with, named by the `color_config` key that sets it.
///
/// There is one for every [`FlatShape`] (see [`Slot::of`], which is exhaustive so that a shape
/// added to the parser cannot go unpainted), and one for each kind of value or piece of syntax
/// that the flattened shapes lack: [`Slot::Filesize`], [`Slot::Duration`], [`Slot::CellPath`]
/// and [`Slot::Type`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Binary,
    Block,
    Bool,
    Closure,
    Custom,
    DateTime,
    Directory,
    External,
    ExternalArg,
    ExternalResolved,
    Filepath,
    Flag,
    Float,
    Garbage,
    GlobInterpolation,
    GlobPattern,
    Int,
    InternalCall,
    Keyword,
    List,
    Literal,
    MatchPattern,
    Nothing,
    Operator,
    Pipe,
    Range,
    RawString,
    Record,
    Redirection,
    Signature,
    String,
    StringInterpolation,
    Table,
    Variable,
    VarDecl,
    /// A filesize literal, `10kb`.
    Filesize,
    /// A duration literal, `5sec`.
    Duration,
    /// A member of a cell path, `name` and `0` in `$x.name.0`.
    CellPath,
    /// A type in a signature, `int` and `string` in `oneof<int, string>`.
    Type,
}

impl Slot {
    /// How many slots there are.
    const COUNT: usize = 39;

    /// Every slot, in the order of the variants, so that the styles of a configuration are
    /// built in one pass and found by the slot's number.
    const ALL: [Slot; Self::COUNT] = [
        Slot::Binary,
        Slot::Block,
        Slot::Bool,
        Slot::Closure,
        Slot::Custom,
        Slot::DateTime,
        Slot::Directory,
        Slot::External,
        Slot::ExternalArg,
        Slot::ExternalResolved,
        Slot::Filepath,
        Slot::Flag,
        Slot::Float,
        Slot::Garbage,
        Slot::GlobInterpolation,
        Slot::GlobPattern,
        Slot::Int,
        Slot::InternalCall,
        Slot::Keyword,
        Slot::List,
        Slot::Literal,
        Slot::MatchPattern,
        Slot::Nothing,
        Slot::Operator,
        Slot::Pipe,
        Slot::Range,
        Slot::RawString,
        Slot::Record,
        Slot::Redirection,
        Slot::Signature,
        Slot::String,
        Slot::StringInterpolation,
        Slot::Table,
        Slot::Variable,
        Slot::VarDecl,
        Slot::Filesize,
        Slot::Duration,
        Slot::CellPath,
        Slot::Type,
    ];

    /// The slot a flattened shape is painted as.
    fn of(shape: &FlatShape) -> Self {
        match shape {
            FlatShape::Binary => Self::Binary,
            FlatShape::Block => Self::Block,
            FlatShape::Bool => Self::Bool,
            FlatShape::Closure => Self::Closure,
            FlatShape::Custom(_) => Self::Custom,
            FlatShape::DateTime => Self::DateTime,
            FlatShape::Directory => Self::Directory,
            FlatShape::External(_) => Self::External,
            FlatShape::ExternalArg => Self::ExternalArg,
            FlatShape::ExternalResolved => Self::ExternalResolved,
            FlatShape::Filepath => Self::Filepath,
            FlatShape::Flag => Self::Flag,
            FlatShape::Float => Self::Float,
            FlatShape::Garbage => Self::Garbage,
            FlatShape::GlobInterpolation => Self::GlobInterpolation,
            FlatShape::GlobPattern => Self::GlobPattern,
            FlatShape::Int => Self::Int,
            FlatShape::InternalCall(_) => Self::InternalCall,
            FlatShape::Keyword => Self::Keyword,
            FlatShape::List => Self::List,
            FlatShape::Literal => Self::Literal,
            FlatShape::MatchPattern => Self::MatchPattern,
            FlatShape::Nothing => Self::Nothing,
            FlatShape::Operator => Self::Operator,
            FlatShape::Pipe => Self::Pipe,
            FlatShape::Range => Self::Range,
            FlatShape::RawString => Self::RawString,
            FlatShape::Record => Self::Record,
            FlatShape::Redirection => Self::Redirection,
            FlatShape::Signature => Self::Signature,
            FlatShape::String => Self::String,
            FlatShape::StringInterpolation => Self::StringInterpolation,
            FlatShape::Subcommand => Self::External,
            FlatShape::Table => Self::Table,
            FlatShape::Variable(_) => Self::Variable,
            FlatShape::VarDecl(_) => Self::VarDecl,
        }
    }

    /// The `color_config` key that styles this slot. For the slots of a shape it is the key
    /// [`FlatShape::as_str`] names, which the tests hold it to.
    fn key(self) -> &'static str {
        match self {
            Self::Binary => "shape_binary",
            Self::Block => "shape_block",
            Self::Bool => "shape_bool",
            Self::Closure => "shape_closure",
            Self::Custom => "shape_custom",
            Self::DateTime => "shape_datetime",
            Self::Directory => "shape_directory",
            Self::External => "shape_external",
            Self::ExternalArg => "shape_externalarg",
            Self::ExternalResolved => "shape_external_resolved",
            Self::Filepath => "shape_filepath",
            Self::Flag => "shape_flag",
            Self::Float => "shape_float",
            Self::Garbage => "shape_garbage",
            Self::GlobInterpolation => "shape_glob_interpolation",
            Self::GlobPattern => "shape_globpattern",
            Self::Int => "shape_int",
            Self::InternalCall => "shape_internalcall",
            Self::Keyword => "shape_keyword",
            Self::List => "shape_list",
            Self::Literal => "shape_literal",
            Self::MatchPattern => "shape_match_pattern",
            Self::Nothing => "shape_nothing",
            Self::Operator => "shape_operator",
            Self::Pipe => "shape_pipe",
            Self::Range => "shape_range",
            Self::RawString => "shape_raw_string",
            Self::Record => "shape_record",
            Self::Redirection => "shape_redirection",
            Self::Signature => "shape_signature",
            Self::String => "shape_string",
            Self::StringInterpolation => "shape_string_interpolation",
            Self::Table => "shape_table",
            Self::Variable => "shape_variable",
            Self::VarDecl => "shape_vardecl",
            Self::Filesize => "shape_filesize",
            Self::Duration => "shape_duration",
            Self::CellPath => "shape_cell_path",
            Self::Type => "shape_type",
        }
    }

    /// The slot a rejected token is drawn as until the cursor has left it: what it is on the
    /// way to being, from its first character. `None` leaves it unstyled.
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

/// The styles of one configuration, one for each [`Slot`].
struct ShapeStyles([Style; Slot::COUNT]);

impl ShapeStyles {
    fn of(config: &Config) -> Self {
        Self(Slot::ALL.map(|slot| get_shape_color(slot.key(), config)))
    }

    fn get(&self, slot: Slot) -> Style {
        self.0[slot as usize]
    }
}

// ---------------------------------------------------------------------------------------------
// The layout: the line cut into painted pieces.
// ---------------------------------------------------------------------------------------------

/// What paints a [`Segment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Text no shape covers: whitespace, comments, the brackets of an empty block.
    Gap,
    /// The style of a slot.
    Slot(Slot),
    /// An external command, whose word is the span: it is painted as resolved when `PATH` has
    /// it and the configuration asks for that.
    External(Span),
}

/// A piece of the line, as byte offsets into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Segment {
    start: usize,
    end: usize,
    kind: Kind,
}

/// Spans the parser flattens as one shape that the syntax tree knows better, and what they are
/// painted as instead. Sorted, for a lookup by span.
#[derive(Default)]
struct Refinements(Vec<(Span, Slot)>);

impl Refinements {
    /// What the syntax tree of `block` says of the spans of the line.
    fn of(working_set: &StateWorkingSet, block: &Block) -> Self {
        let mut found = Vec::new();
        block.flat_map(working_set, &Self::refine, &mut found);
        found.sort_unstable_by_key(|(span, _)| *span);
        Self(found)
    }

    /// The spans `expression` itself refines.
    fn refine(expression: &Expression) -> Vec<(Span, Slot)> {
        let member = |member: &PathMember| match member {
            PathMember::String { span, .. } | PathMember::Int { span, .. } => {
                (*span, Slot::CellPath)
            }
        };
        match &expression.expr {
            // A number and its unit are one value; the parser flattens the unit as a string.
            Expr::ValueWithUnit(value) => {
                let slot = match value.unit.item {
                    Unit::Filesize(_) => Slot::Filesize,
                    _ => Slot::Duration,
                };
                vec![(value.expr.span, slot), (value.unit.span, slot)]
            }
            Expr::Range(range) => {
                let next = range.next.as_ref().map(|_| range.operator.next_op_span);
                std::iter::once(range.operator.span)
                    .chain(next)
                    .map(|span| (span, Slot::Range))
                    .collect()
            }
            Expr::FullCellPath(path) => path.tail.iter().map(member).collect(),
            Expr::CellPath(path) => path.members.iter().map(member).collect(),
            _ => Vec::new(),
        }
    }

    /// The slot `span` is refined to, if it is.
    fn get(&self, span: Span) -> Option<Slot> {
        let at = self.0.binary_search_by_key(&span, |(span, _)| *span).ok()?;
        Some(self.0[at].1)
    }
}

/// The line cut into segments, with its brackets paired.
struct Layout {
    /// Ordered, adjacent, and covering the line.
    segments: Vec<Segment>,
    /// Each bracket of the line that is code, with the one it pairs with, sorted by position.
    pairs: Vec<(usize, usize)>,
}

impl Layout {
    /// Cuts `line` along `shapes`, which are spans of the engine state where the line starts at
    /// `offset`, as refined by `refinements`.
    fn new(
        line: &str,
        shapes: &[(Span, FlatShape)],
        refinements: &Refinements,
        declared_brackets: &[(usize, usize)],
        offset: usize,
    ) -> Self {
        // Both ends of a span are moved to a character boundary, so that cutting never panics.
        let snap = |at: usize| (at..=line.len()).find(|&at| line.is_char_boundary(at));
        let mut cut: Vec<Segment> = Vec::with_capacity(shapes.len() * 2 + 1);
        let mut laid = 0;
        for (raw, shape) in shapes {
            // The shape of an aliased external is painted where the alias is written.
            let (span, kind) = match shape {
                FlatShape::External(alias) => (**alias, Kind::External(*raw)),
                _ => (
                    *raw,
                    Kind::Slot(refinements.get(*raw).unwrap_or_else(|| Slot::of(shape))),
                ),
            };
            // Text of the engine state, such as the definition of an alias, is not on the line.
            let Some(start) = span.start.checked_sub(offset) else {
                continue;
            };
            let end = span.end.saturating_sub(offset).min(line.len());
            let (Some(start), Some(end)) = (snap(start), snap(end)) else {
                continue;
            };
            if end <= laid {
                // The same text again. The generic shape of a word, a string, gives way to a
                // more telling one the parser also flattened for it, such as a variable.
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

        // Signatures are cut finer, and the brackets of everything that is code are collected.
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
        let declared_pairs = declared_brackets
            .iter()
            .filter_map(|&(open, close)| {
                Some((open.checked_sub(offset)?, close.checked_sub(offset)?))
            })
            .filter(|&(open, close)| line.is_char_boundary(open) && line.is_char_boundary(close))
            .flat_map(|(open, close)| [(open, close), (close, open)]);
        pairs.extend(declared_pairs);
        pairs.sort_unstable();
        pairs.dedup_by_key(|(at, _)| *at);
        Self { segments, pairs }
    }

    /// The pair of brackets the cursor is at, as their positions in order: the one it is on,
    /// or failing that the one it has just passed.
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

/// Records the brackets of `line[start..end]` in `out`, as their positions and bytes, leaving
/// out those in a comment.
fn scan_brackets(line: &str, start: usize, end: usize, out: &mut Vec<(usize, u8)>) {
    let bytes = line.as_bytes();
    let mut at = start;
    while at < end {
        match bytes[at] {
            // A comment starts a word, and runs to the end of its line.
            b'#' if at == 0 || bytes[at - 1].is_ascii_whitespace() => {
                at = line[at..end].find('\n').map_or(end, |newline| at + newline);
                continue;
            }
            byte @ (b'{' | b'}' | b'[' | b']' | b'(' | b')') => out.push((at, byte)),
            _ => {}
        }
        at += 1;
    }
}

/// Pairs the brackets of `brackets`, in order of position: each closing bracket with the last
/// one open if it is of its kind, and with none otherwise, so that a stray one pairs with
/// nothing and leaves the rest as they were. Both ways, sorted by the first.
fn pair_up(brackets: &[(usize, u8)]) -> Vec<(usize, usize)> {
    let mut open: Vec<(usize, u8)> = Vec::new();
    let mut pairs = Vec::new();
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

// ---------------------------------------------------------------------------------------------
// Signatures.
// ---------------------------------------------------------------------------------------------

/// What the next word of a signature is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// A parameter, after a comma or the bracket.
    Name,
    /// A type, after a colon or an arrow.
    Type,
    /// A default value, after an equals sign.
    Value,
}

/// Whether `c` ends a word of a signature.
fn ends_word(c: char) -> bool {
    c.is_whitespace() || matches!(c, ',' | ':' | '=' | '?' | '<' | '>' | '(' | ')' | '[' | ']')
}

/// Cuts the signature `whole` of `line` into segments pushed to `out`, and records its brackets
/// in `brackets`.
///
/// The parser flattens a signature as one piece. Cut here, a parameter is a name, a flag is a
/// flag, each type is a type, and what joins them is an operator, so that the choices of a
/// `oneof<int, string>` read as two types apart. A comment is left unstyled, and a default value
/// is painted as the kind of value it is.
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
                // A string runs to its closing quote; in double quotes a backslash escapes one.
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
            // The commas between the choices of a type are told apart from those between
            // parameters.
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
                // A name in a record type, `a` in `record<a: int>`, is followed by its colon.
                let named = rest[len..].trim_start_matches([' ', '\t']).starts_with(':');
                let slot = match next {
                    Next::Value => {
                        next = Next::Name;
                        value_slot(&rest[..len])
                    }
                    Next::Type if !named => {
                        // `list<int>` goes on with its types; a plain one ends the annotation.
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

/// The slot a default value in a signature is painted as, from how it is written.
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
        // A number with a unit.
        _ if word.starts_with(|c: char| c.is_ascii_digit()) => Slot::Int,
        _ => Slot::Signature,
    }
}

// ---------------------------------------------------------------------------------------------
// The parse.
// ---------------------------------------------------------------------------------------------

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
    /// The line cut into the pieces that are painted, which need not be cut again unless the
    /// line changes.
    layout: Arc<Layout>,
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
        if let Some(cache) = lock(&self.0).as_ref()
            && cache.line == line
            && cache.engine == engine
        {
            return cache.parsed.clone();
        }

        let parsed = parse_highlight_line(engine_state, line);
        *lock(&self.0) = Some(HighlightCache {
            line: line.to_string(),
            engine,
            parsed: parsed.clone(),
        });
        parsed
    }
}

#[cfg(test)]
impl LineParseCache {
    /// Whether the last parse kept is of `line`.
    pub(crate) fn holds(&self, line: &str) -> bool {
        lock(&self.0)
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

// ---------------------------------------------------------------------------------------------
// Kept between paints.
// ---------------------------------------------------------------------------------------------

/// What the line's externals were found to be on `PATH`, kept briefly: a program resolves or it
/// does not, and searching every directory of `PATH` again on each keystroke buys nothing.
#[derive(Default)]
struct ResolvedExternals {
    /// The directory and `PATH` the answers are for. Another one drops them all.
    surroundings: Option<(Option<AbsolutePathBuf>, Option<String>)>,
    seen: HashMap<String, (Instant, bool)>,
}

/// What a highlighter keeps from one paint to the next.
#[derive(Default)]
struct Caches {
    /// The styles of the configuration last painted with.
    styles: Mutex<Option<(Arc<Config>, Arc<ShapeStyles>)>>,
    externals: Mutex<ResolvedExternals>,
}

impl Caches {
    /// The styles of `config`: those of the last paint if it was with the same configuration.
    fn styles(&self, config: &Arc<Config>) -> Arc<ShapeStyles> {
        let mut kept = lock(&self.styles);
        match kept.as_ref() {
            Some((seen, styles)) if Arc::ptr_eq(seen, config) => Arc::clone(styles),
            _ => {
                let styles = Arc::new(ShapeStyles::of(config));
                *kept = Some((Arc::clone(config), Arc::clone(&styles)));
                styles
            }
        }
    }

    /// Whether the external whose word is `raw_span` resolves, as [`external_is_resolved`] says,
    /// unless a paint a moment ago already asked.
    fn external_is_resolved(
        &self,
        engine_state: &EngineState,
        stack: &Stack,
        line: &str,
        global_span_offset: usize,
        raw_span: Span,
    ) -> bool {
        let word = span_text(line, global_span_offset, engine_state, raw_span).into_owned();
        let surroundings = (
            engine_state.cwd(Some(stack)).ok(),
            env::path_str(engine_state, stack, raw_span).ok(),
        );
        {
            let mut kept = lock(&self.externals);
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
        // The search is the slow part, and the lock is not held for it.
        let resolved =
            external_is_resolved(engine_state, stack, line, global_span_offset, raw_span);
        let mut kept = lock(&self.externals);
        if kept.seen.len() >= EXTERNALS_KEPT {
            kept.seen.clear();
        }
        kept.seen.insert(word, (Instant::now(), resolved));
        resolved
    }
}

// ---------------------------------------------------------------------------------------------
// The highlighter.
// ---------------------------------------------------------------------------------------------

pub struct NuHighlighter {
    pub engine_state: Arc<EngineState>,
    pub stack: Arc<Stack>,
    cache: LineParseCache,
    caches: Caches,
}

impl NuHighlighter {
    pub fn new(engine_state: Arc<EngineState>, stack: Arc<Stack>) -> Self {
        Self {
            engine_state,
            stack,
            cache: LineParseCache::default(),
            caches: Caches::default(),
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
            Cursor::Editing(cursor),
            &parsed,
            &self.caches,
        )
        .text
    }

    fn should_expand_abbr(&self, line: &str, cursor: usize, context: AbbrExpandContext) -> bool {
        let parsed = self.parsed_line(line);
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

/// Where the cursor is, and what that means for a paint.
#[derive(Clone, Copy)]
enum Cursor {
    /// A line being edited: a token the parser rejects is not drawn as an error while the cursor
    /// is on it, or the line ends in it, as it is probably not finished.
    Editing(usize),
    /// A line as it stands, such as one `nu-highlight` is given: every error is drawn.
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
    style_parsed(
        engine_state,
        stack,
        line,
        Cursor::Settled(cursor),
        &parsed,
        &Caches::default(),
    )
}

/// Whether the rejected token at `start..end` of `line` may yet be finished by a typist at
/// `cursor`: the cursor is in it or at its end, or the line ends in it and the cursor is beyond.
fn is_pending(line: &str, start: usize, end: usize, cursor: usize) -> bool {
    (start..=end).contains(&cursor) || (cursor > end && line[end..].trim().is_empty())
}

fn style_parsed(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    cursor: Cursor,
    parsed: &ParsedHighlight,
    caches: &Caches,
) -> HighlightResult {
    let config = stack.get_config(engine_state);
    let styles = caches.styles(&config);
    let layout = parsed.layout.as_ref();
    let mut result = HighlightResult::default();
    result.text.buffer.reserve(layout.segments.len());

    let mut at = cursor.at().min(line.len());
    while !line.is_char_boundary(at) {
        at -= 1;
    }
    let marks = layout.matching(line, at);
    let mark_style = |style: Style| get_matching_brackets_style(style, &config);

    // Neighbours of one style are one piece of text.
    let mut push = |style: Style, from: usize, to: usize| {
        if from >= to {
            return;
        }
        let text = &line[from..to];
        match result.text.buffer.last_mut() {
            Some((last, buffer)) if *last == style => buffer.push_str(text),
            _ => result.text.buffer.push((style, text.to_owned())),
        }
    };

    for &Segment { start, end, kind } in &layout.segments {
        let style = match kind {
            Kind::Gap => Style::new(),
            // Highlighting externals has a config point because of concerns that using which to
            // resolve externals may slow down things too much.
            Kind::External(raw) => {
                let resolved = config.highlight_resolved_externals
                    && caches.external_is_resolved(
                        engine_state,
                        stack,
                        line,
                        parsed.global_span_offset,
                        raw,
                    );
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
            push(mark_style(style), mark, mark + 1);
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
    if span.start >= global_span_offset && end <= line.len() && start <= end {
        Cow::Borrowed(&line[start..end])
    } else {
        String::from_utf8_lossy(engine_state.get_span_contents(span))
    }
}

pub(crate) fn external_is_resolved(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    global_span_offset: usize,
    raw_span: Span,
) -> bool {
    let word = span_text(line, global_span_offset, engine_state, raw_span);
    let paths = env::path_str(engine_state, stack, raw_span).ok();
    let word_os = OsStr::new(word.as_ref());
    let paths_os = paths.as_deref().map(OsStr::new);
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
        let engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        NuHighlighter::new(Arc::new(engine_state), Arc::new(Stack::new()))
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

    /// Every flattened shape is painted by the slot of its own `color_config` key.
    #[test]
    fn slots_are_styled_by_the_key_of_their_shape() {
        let span = Span::unknown();
        let shapes = [
            FlatShape::Binary,
            FlatShape::Block,
            FlatShape::Bool,
            FlatShape::Closure,
            FlatShape::Custom(DeclId::new(0)),
            FlatShape::DateTime,
            FlatShape::Directory,
            FlatShape::External(Box::new(span)),
            FlatShape::ExternalArg,
            FlatShape::ExternalResolved,
            FlatShape::Filepath,
            FlatShape::Flag,
            FlatShape::Float,
            FlatShape::Garbage,
            FlatShape::GlobInterpolation,
            FlatShape::GlobPattern,
            FlatShape::Int,
            FlatShape::InternalCall(DeclId::new(0)),
            FlatShape::Keyword,
            FlatShape::List,
            FlatShape::Literal,
            FlatShape::MatchPattern,
            FlatShape::Nothing,
            FlatShape::Operator,
            FlatShape::Pipe,
            FlatShape::Range,
            FlatShape::RawString,
            FlatShape::Record,
            FlatShape::Redirection,
            FlatShape::Signature,
            FlatShape::String,
            FlatShape::StringInterpolation,
            FlatShape::Subcommand,
            FlatShape::Table,
            FlatShape::Variable(VarId::new(0)),
            FlatShape::VarDecl(VarId::new(0)),
        ];
        for shape in shapes {
            assert_eq!(Slot::of(&shape).key(), shape.as_str(), "{shape:?}");
        }
    }

    /// The slots are in the order their styles are looked up by, and each has a default style
    /// in the configuration.
    #[test]
    fn every_slot_has_a_place_and_a_default() {
        let defaults = default_color_config();
        for (place, slot) in Slot::ALL.into_iter().enumerate() {
            assert_eq!(slot as usize, place, "{slot:?}");
            assert!(defaults.contains_key(slot.key()), "{}", slot.key());
        }
    }

    /// Whatever the line, its segments follow one another from its start to its end.
    #[rstest]
    #[case::empty("")]
    #[case::unfinished_string("echo \"abc")]
    #[case::unfinished_block("if true { 1 } else {")]
    #[case::empty_block("let a = ()")]
    #[case::unicode("$\"é(1 + 2)é\" | str trim # ü")]
    #[case::signature("def f [a: oneof<int, string>, --flag(-f): int = 5, ...rest] { }")]
    #[case::alias("alias ll = ls -l; ll")]
    fn the_layout_covers_the_line(#[case] line: &str) {
        let engine_state = shell_highlighter().engine_state;
        let layout = parse_highlight_line(&engine_state, line).layout;
        let mut at = 0;
        for segment in &layout.segments {
            assert_eq!(segment.start, at, "{:?} in {line:?}", layout.segments);
            assert!(segment.end > segment.start, "{segment:?} in {line:?}");
            at = segment.end;
        }
        assert_eq!(at, line.len());
    }

    /// A number and its unit are one value, in the style of its type, not an int by a string.
    #[rstest]
    #[case::filesize("10kb", "shape_filesize")]
    #[case::duration("5min", "shape_duration")]
    fn a_value_with_a_unit_is_painted_whole(#[case] line: &str, #[case] key: &str) {
        let h = shell_highlighter();
        assert_eq!(style_of(&h, line, line), style(key));
        assert_ne!(style(key), style("shape_int"));
        assert_ne!(style(key), style("shape_string"));
    }

    #[test]
    fn the_operators_of_a_range_are_range_operators() {
        let h = shell_highlighter();
        assert_eq!(style_of(&h, "1..10", ".."), style("shape_range"));
        assert_eq!(style_of(&h, "1..10", "10"), style("shape_int"));
        // The operator of the step too.
        assert_eq!(
            styles_at(&h, "1..2..10", 0, 1..3),
            [style("shape_range"); 2]
        );
        assert_eq!(
            styles_at(&h, "1..2..10", 0, 4..6),
            [style("shape_range"); 2]
        );
    }

    #[test]
    fn the_members_of_a_cell_path_are_not_strings() {
        let h = shell_highlighter();
        let member = style("shape_cell_path");
        assert_eq!(style_of(&h, "$env.PATH.0", "PATH"), member);
        assert_eq!(style_of(&h, "$env.PATH.0", "0"), member);
        assert_eq!(style_of(&h, "ls | get name", "name"), member);
        // The column of a row condition is read as the cell path it is, not as a word.
        assert_eq!(style_of(&h, "ls | where size > 1", "size"), member);
        assert_ne!(member, style("shape_string"));
    }

    /// The choices of a `oneof` are types, and the commas and brackets between them are not.
    #[test]
    fn the_choices_of_a_oneof_are_told_apart() {
        let h = shell_highlighter();
        let line = "def f [a: oneof<int, string>, b?: int = 5, --flag(-f): bool = true] { }";
        let (ty, op) = (style("shape_type"), style("shape_operator"));
        let name = style("shape_signature");
        assert_eq!(style_of(&h, line, "oneof"), ty);
        let open = line.find("<int").expect("an angle bracket");
        assert_eq!(styles_at(&h, line, 0, open..open + 1), [op]);
        let first = line.find("int,").expect("a choice");
        assert_eq!(styles_at(&h, line, 0, first..first + 3), [ty; 3]);
        assert_eq!(style_of(&h, line, "string"), ty);
        let comma = line.find("int,").map(|at| at + 3).expect("a comma");
        assert_eq!(styles_at(&h, line, 0, comma..comma + 1), [op]);
        // The comma between two parameters is not one of the choices.
        let between = line.find("string>,").map(|at| at + 7).expect("a comma");
        assert_eq!(styles_at(&h, line, 0, between..between + 1), [name]);
        assert_eq!(style_of(&h, line, "--flag"), style("shape_flag"));
        assert_eq!(style_of(&h, line, "-f"), style("shape_flag"));
        assert_eq!(style_of(&h, line, "5"), style("shape_int"));
        assert_eq!(style_of(&h, line, "true"), style("shape_bool"));
        assert_eq!(style_of(&h, line, "a:"), name);
        assert_ne!(ty, op);
        assert_ne!(ty, name);
    }

    #[test]
    fn a_record_type_names_its_fields_and_types_its_values() {
        let h = shell_highlighter();
        let line = "def f [r: record<name: string, size: int>] { }";
        let (ty, name) = (style("shape_type"), style("shape_signature"));
        assert_eq!(style_of(&h, line, "name"), name);
        assert_eq!(style_of(&h, line, "string"), ty);
        assert_eq!(style_of(&h, line, "size"), name);
        assert_eq!(style_of(&h, line, "int"), ty);
    }

    /// An extern and a type written in the completion language are painted by their parts:
    /// flags, markers, literals, alternatives, sources, and the signature's names and types.
    #[test]
    fn the_completion_language_is_painted_by_its_parts() {
        let h = shell_highlighter();
        let (flag, op, ty) = (
            style("shape_flag"),
            style("shape_operator"),
            style("shape_type"),
        );
        let line =
            r#"extern tool [--[no-]track(-t), "-c:<s: string@[v a]>": string, host: string@hosts]"#;
        assert_eq!(style_of(&h, line, "track"), flag);
        assert_eq!(style_of(&h, line, "[no-]"), op);
        assert_eq!(style_of(&h, line, "-t"), flag);
        assert_eq!(style_of(&h, line, "\"-c:"), flag);
        let at = line.find("@hosts").expect("a source");
        assert_eq!(styles_at(&h, line, 0, at..at + 1), [op]);
        assert_eq!(style_of(&h, line, "hosts"), style("shape_keyword"));
        // The value's type after the quoted spelling is still a type.
        let after = line
            .find(">\": string")
            .map(|at| at + 4)
            .expect("the value's type");
        assert_eq!(styles_at(&h, line, 0, after..after + 6), [ty; 6]);
        assert_eq!(style_of(&h, line, "host:"), style("shape_signature"));

        let line = r#"type target = [(user: string "@")? host: string] | [$user]"#;
        assert_eq!(style_of(&h, line, "\"@\""), style("shape_string"));
        assert_eq!(style_of(&h, line, "?"), op);
        assert_eq!(style_of(&h, line, "|"), style("shape_pipe"));
        assert_eq!(style_of(&h, line, "$user"), style("shape_literal"));
        let user = line.find("user: string").map(|at| at + 6).expect("a type");
        assert_eq!(styles_at(&h, line, 0, user..user + 6), [ty; 6]);
    }

    /// A highlighter whose engine state has what `source` declares.
    fn declaring(source: &str) -> NuHighlighter {
        let mut engine_state = crate::add_cli_context(nu_command::add_shell_command_context(
            nu_cmd_lang::create_default_context(),
        ));
        let mut working_set = StateWorkingSet::new(&engine_state);
        let _ = parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{:?}",
            working_set.parse_errors
        );
        let delta = working_set.render();
        engine_state
            .merge_delta(delta)
            .expect("the declarations merge");
        NuHighlighter::new(Arc::new(engine_state), Arc::new(Stack::new()))
    }

    const DECLARED: &str = r##"
        def tmux-variables [] { [] }
        type tmux-format = [(text | "#{" tmux-expr "}")*]
        type tmux-expr = string@tmux-variables
                       | ["#{" tmux-expr "}"]
                       | ["?" tmux-expr "," tmux-format "," tmux-format]
                       | [("==" | "!=") ":" tmux-expr "," tmux-expr]
        type tmux-target = [session: string (":" window: string ("." pane: string)?)?]
        extern tmux [-L: string, ...commands: string@(command --until [";"] --repeat)]
        extern "tmux new-window" [-d, -t: tmux-target, -F: tmux-format]
        type find-expr = [find-term (("-o" | "-a")? find-term)*]
        type find-term = ["!" find-term] | ["(" find-expr ")"] | [-name: glob] | [-type: string@[f d l]]
                       | [-exec: string@(command --until [";" "+"])] | [-print]
        extern find [...start: path, ...expr: find-expr]
        type ssh-target = [(user: string "@")? host: string (":" port: int)?]
        extern ssh [destination: ssh-target, ...command: string@(remote destination)]
    "##;

    /// Inside the arguments of a declared extern, pieces are painted by what reads them; the
    /// quotes of a quoted argument stay an external argument's, as they are for `^tmux`.
    #[test]
    fn declared_arguments_are_painted_by_their_pieces() {
        let h = declaring(DECLARED);
        let (op, string, flag) = (
            style("shape_operator"),
            style("shape_string"),
            style("shape_flag"),
        );
        let line = "tmux new-window -F '#{?#{==:#{pane_current_command},vim},a,b}' -t work:2.1";
        assert_eq!(style_of(&h, line, "'"), style("shape_externalarg"));
        assert_eq!(style_of(&h, line, "#{?"), op);
        assert_eq!(style_of(&h, line, "pane_current_command"), string);
        // The branches of `?` are free text between operators, left as the argument is.
        let at = line.find(",a,b}").expect("the branches");
        let arg = style("shape_externalarg");
        assert_eq!(
            styles_at(&h, line, line.len(), at..at + 5),
            [op, arg, op, arg, op]
        );
        assert_eq!(style_of(&h, line, "-t"), flag);
        let at = line.find("work:2.1").expect("a target");
        let target = [string, string, string, string, op, string, op, string];
        assert_eq!(styles_at(&h, line, line.len(), at..at + 8), target);

        let line = "ssh bob@host:22";
        assert_eq!(style_of(&h, line, "bob"), string);
        assert_eq!(style_of(&h, line, "@"), op);
        assert_eq!(style_of(&h, line, "22"), style("shape_int"));

        // An external of the name, and the shipped `sudo` running it.
        for line in [
            "^find . '(' -name '*.tmp' -o -type f ')' -exec rm '{}' +",
            "sudo find . '(' -name '*.tmp' -o -type f ')' -exec rm '{}' +",
        ] {
            assert_eq!(style_of(&h, line, "-name"), flag, "{line}");
            assert_eq!(style_of(&h, line, "-o"), style("shape_keyword"), "{line}");
            assert_eq!(
                style_of(&h, line, "*.tmp"),
                style("shape_filepath"),
                "{line}"
            );
            assert_eq!(style_of(&h, line, "rm"), style("shape_external"), "{line}");
            assert_eq!(style_of(&h, line, "+"), op, "{line}");
        }
        let line = "sudo find . -type f";
        assert_eq!(style_of(&h, line, "find"), style("shape_external"));
    }

    /// The brackets a declared sequence writes match, inside quotes too.
    #[test]
    fn declared_brackets_match() {
        let h = declaring(DECLARED);
        let line = "tmux new-window -F '#{?#{==:#{pane_current_command},vim},a,b}'";
        let open = line.find("#{").expect("a format") + 1;
        let close = line.rfind('}').expect("its end");
        assert_eq!(underlined(&h, line, open), [open, close]);
        let inner = line.find("#{p").expect("a variable") + 1;
        let inner_close = line.find("},vim").expect("its end");
        assert_eq!(underlined(&h, line, inner), [inner, inner_close]);

        let line = "^find . '(' -name x ')'";
        let (open, close) = (
            line.find('(').expect("open"),
            line.find(')').expect("close"),
        );
        assert_eq!(underlined(&h, line, open), [open, close]);
    }

    /// While a line is typed, every prefix of it paints without a panic, as far as it reads.
    #[test]
    fn declared_lines_paint_while_typed() {
        let h = declaring(DECLARED);
        for line in [
            "tmux new-window -F '#{?#{==:#{pane_current_command},vim},a,b}' -t work:2.1 ; new-window -d",
            "sudo find . '(' ! -name '*.tmp' -o -type f ')' -exec rm '{}' +",
            "ssh bob@host:22 uptime",
        ] {
            for end in (0..=line.len()).filter(|&end| line.is_char_boundary(end)) {
                let prefix = &line[..end];
                assert_eq!(h.highlight(prefix, end).raw_string(), prefix);
            }
        }
        let line = "tmux new-window -F '#{?#{==:#{pane_cur";
        assert_eq!(style_of(&h, line, "#{?"), style("shape_operator"));
        assert_eq!(style_of(&h, line, "pane_cur"), style("shape_string"));
    }

    /// Painting never runs a provider.
    #[test]
    fn declared_lines_paint_without_running_providers() {
        let marker = std::env::temp_dir().join(format!("nu-highlight-ran-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let source = format!(
            "def tmux-variables [] {{ touch '{}'; [pane_id] }}\n{}",
            marker.display(),
            DECLARED.replacen("def tmux-variables [] { [] }", "", 1)
        );
        let h = declaring(&source);
        let line = "tmux new-window -F '#{pane_id}#{?#{==:#{pane_current_command},vim},a,b}'";
        for end in 0..=line.len() {
            h.highlight(&line[..end], end);
        }
        assert_eq!(style_of(&h, line, "pane_id"), style("shape_string"));
        assert!(!marker.exists(), "a provider ran while painting");
    }

    /// The brackets of the pair under the cursor, as positions in the line.
    #[rstest]
    #[case::block_at_the_end("if true { 1 } else { 2 }", 23, &[19, 23])]
    #[case::keyword_branch_on_open("if true { 1 } else { 2 }", 19, &[19, 23])]
    #[case::match_arms("let x = 1; match $x { 1 => 2 }", 20, &[20, 29])]
    #[case::empty_subexpression("let a = ()", 8, &[8, 9])]
    #[case::just_passed("(1 + 2) | math abs", 7, &[0, 6])]
    #[case::list("[1, [2], 3]", 0, &[0, 10])]
    #[case::inner_list("[1, [2], 3]", 4, &[4, 6])]
    #[case::not_the_one_in_a_string("echo \"(\" (1)", 9, &[9, 11])]
    #[case::not_the_one_in_a_comment("(1) # (", 0, &[0, 2])]
    #[case::signature("def f [a: int] { }", 6, &[6, 13])]
    #[case::unclosed("(1 + 2", 0, &[])]
    #[case::mismatched("(1 + 2]", 0, &[])]
    #[case::not_on_a_bracket("(1 + 2)", 3, &[])]
    #[case::nothing_before_the_start("1 + (2)", 0, &[])]
    fn the_pair_under_the_cursor_is_underlined(
        #[case] line: &str,
        #[case] cursor: usize,
        #[case] expected: &[usize],
    ) {
        let h = shell_highlighter();
        assert_eq!(
            underlined(&h, line, cursor),
            expected,
            "{line:?} at {cursor}"
        );
    }

    /// A token the parser rejects is not an error while it is being typed, only once the cursor
    /// has gone on.
    #[test]
    fn an_unfinished_token_is_not_drawn_as_an_error() {
        let h = shell_highlighter();
        let garbage = style("shape_garbage");
        for (line, cursor) in [
            ("echo $e", 7),
            ("1 +", 3),
            ("1 + ", 4),
            ("$", 1),
            ("echo $e", 6),
        ] {
            let painted = styles_at(&h, line, cursor, 0..line.len());
            assert!(
                !painted.contains(&garbage),
                "{line:?} at {cursor} is drawn as an error"
            );
        }
        // The variable being typed is drawn as the variable it is on the way to being.
        assert_eq!(style_of(&h, "echo $e", "$e"), style("shape_variable"));

        // Once the cursor has left it, or there is more after it, it is one.
        for (line, cursor) in [("echo $e | ls", 12), ("echo $e", 2), ("echo $e | ls", 8)] {
            let painted = styles_at(&h, line, cursor, 5..7);
            assert_eq!(painted, [garbage, garbage], "{line:?} at {cursor}");
        }
    }

    /// `nu-highlight` and the like draw a line as it stands, errors and all.
    #[test]
    fn a_settled_line_draws_every_error() {
        let engine_state = shell_highlighter().engine_state;
        let stack = Stack::new();
        let result = highlight_syntax(&engine_state, &stack, "echo $e", 7);
        assert_eq!(result.found_garbage, Some(Span::new(5, 7)));
        let (style, text) = &result.text.buffer[result.text.buffer.len() - 1];
        assert_eq!(
            (text.as_str(), *style),
            ("$e", self::style("shape_garbage"))
        );
    }

    /// Moving the cursor over text with no bracket in it repaints nothing: no flicker, and no
    /// shifting of what is drawn.
    #[test]
    fn the_cursor_moves_over_plain_text_without_a_change() {
        let h = shell_highlighter();
        let line = "ls | where size > 10kb | get name # é";
        let first = h.highlight(line, 0).buffer;
        for cursor in (0..=line.len()).filter(|&at| line.is_char_boundary(at)) {
            assert_eq!(
                h.highlight(line, cursor).buffer,
                first,
                "cursor at {cursor}"
            );
        }
    }

    /// Typing a line one character at a time paints each prefix whole, wherever the cursor is.
    #[rstest]
    #[case("def f [a: oneof<int, string>] { \"é\" | str trim }")]
    #[case("ls | where size > 10kb # (c")]
    #[case("$\"é(1 + 2)é\" | [1 ..2] | get 0.é")]
    #[case("r#'a'# | { a: [1 2] } | to nuon")]
    fn every_prefix_of_a_line_is_painted_whole(#[case] line: &str) {
        let h = shell_highlighter();
        for end in (0..=line.len()).filter(|&at| line.is_char_boundary(at)) {
            let prefix = &line[..end];
            for cursor in (0..=end).filter(|&at| prefix.is_char_boundary(at)) {
                assert_eq!(h.highlight(prefix, cursor).raw_string(), prefix);
            }
        }
    }

    #[test]
    fn the_styles_of_a_configuration_are_built_once() {
        let caches = Caches::default();
        let config = Arc::new(Config::default());
        let first = caches.styles(&config);
        assert!(Arc::ptr_eq(&first, &caches.styles(&config)));
        assert!(!Arc::ptr_eq(
            &first,
            &caches.styles(&Arc::new(Config::default()))
        ));
    }

    #[test]
    fn an_external_is_looked_for_on_path_once_in_a_while() {
        let engine_state = EngineState::new();
        let stack = Stack::new();
        let caches = Caches::default();
        let line = "definitely-not-a-program-here";
        let span = Span::new(
            engine_state.next_span_start(),
            engine_state.next_span_start() + line.len(),
        );
        let resolved = |caches: &Caches| {
            caches.external_is_resolved(&engine_state, &stack, line, span.start, span)
        };
        assert!(!resolved(&caches));
        assert!(lock(&caches.externals).seen.contains_key(line));
        assert!(!resolved(&caches));
        assert_eq!(lock(&caches.externals).seen.len(), 1);
    }

    #[rstest]
    // strings
    #[case("echo \"abc", Some(StringOrComment::String('"')))]
    #[case("echo \"abc\"", None)]
    #[case("echo 'ab\"c", Some(StringOrComment::String('\'')))]
    #[case("echo `abc", Some(StringOrComment::String('`')))]
    #[case("echo r#'abc", Some(StringOrComment::String('\'')))]
    #[case("echo r#'abc'#", None)]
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
}
