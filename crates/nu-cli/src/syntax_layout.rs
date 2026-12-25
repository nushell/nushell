//! A parsed line laid out for painting: segments that cover it exactly, and the brackets that
//! belong together.

use nu_parser::{FlatShape, FlattenedBlock};
use nu_protocol::{
    Span,
    ast::{Block, Expr, Expression, PathMember, Traverse, Unit},
    engine::StateWorkingSet,
};
use std::ops::Range;

/// What a segment is painted as.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Paint {
    /// No style: whitespace, comments and whatever else the parser gives no shape.
    Plain,
    /// The style of this key of `$env.config.color_config`.
    Key(&'static str),
    /// The program run by this name, which for an alias is not the word on the line.
    Program(Box<str>),
}

#[derive(Debug)]
pub(crate) struct Segment {
    pub(crate) range: Range<usize>,
    pub(crate) paint: Paint,
}

pub(crate) struct Layout {
    pub(crate) segments: Vec<Segment>,
    /// The offsets of each opening bracket and its closing one.
    pairs: Vec<(usize, usize)>,
}

impl Layout {
    /// Lays out `line`, which starts at `offset` in the spans of `flattened`, the shapes of
    /// `block`.
    pub(crate) fn new(
        working_set: &StateWorkingSet,
        block: &Block,
        flattened: &FlattenedBlock,
        line: &str,
        offset: usize,
    ) -> Self {
        let mut refined = Vec::new();
        block.flat_map(working_set, &refine, &mut refined);
        refined.sort_unstable();
        let snap = |at: usize| line.ceil_char_boundary(at.min(line.len()));

        let mut builder = Builder::new(line);
        for (raw, shape) in &flattened.shapes {
            // An alias of an external is flattened to where it is defined.
            let (span, paint) = match shape {
                FlatShape::External(on_line) => {
                    let name = String::from_utf8_lossy(working_set.get_span_contents(*raw));
                    (**on_line, Paint::Program(name.into()))
                }
                _ => {
                    let key = match refined.binary_search_by_key(raw, |(span, _)| *span) {
                        Ok(found) => refined[found].1,
                        Err(_) => shape.as_str(),
                    };
                    (*raw, Paint::Key(key))
                }
            };
            if let Some(on_line) = span.within_text(offset) {
                builder.lay(snap(on_line.start)..snap(on_line.end), paint);
            }
        }
        builder.gap(line.len());

        let mut pairs = builder.pairs;
        let declared = flattened.brackets.iter();
        pairs.extend(
            declared.filter_map(|(o, c)| Some((o.checked_sub(offset)?, c.checked_sub(offset)?))),
        );
        Self {
            segments: builder.segments,
            pairs,
        }
    }

    /// The external programs of the line, each with its name.
    pub(crate) fn programs(&self) -> impl Iterator<Item = (&Range<usize>, &str)> {
        self.segments.iter().filter_map(|segment| {
            let Paint::Program(name) = &segment.paint else {
                return None;
            };
            Some((&segment.range, name.as_ref()))
        })
    }

    /// The pair of the bracket at `cursor`, or of the one right before it.
    pub(crate) fn matching(&self, cursor: usize) -> Option<[usize; 2]> {
        [Some(cursor), cursor.checked_sub(1)]
            .into_iter()
            .flatten()
            .find_map(|at| self.pairs.iter().find(|&&(o, c)| o == at || c == at))
            .map(|&(open, close)| [open, close])
    }
}

/// The parts of `expression` painted more finely than their shapes tell.
fn refine(expression: &Expression) -> Vec<(Span, &'static str)> {
    let members = |members: &[PathMember]| {
        let spans = members.iter().map(|member| match member {
            PathMember::String { span, .. } | PathMember::Int { span, .. } => *span,
        });
        spans.map(|span| (span, "shape_cell_path")).collect()
    };
    match &expression.expr {
        Expr::ValueWithUnit(value) => {
            let key = match value.unit.item {
                Unit::Filesize(_) => "shape_filesize",
                _ => "shape_duration",
            };
            vec![(value.expr.span, key), (value.unit.span, key)]
        }
        Expr::Range(range) => {
            let next = range.next.as_ref().map(|_| range.operator.next_op_span);
            let spans = std::iter::once(range.operator.span).chain(next);
            spans.map(|span| (span, "shape_range")).collect()
        }
        Expr::FullCellPath(path) => members(&path.tail),
        Expr::CellPath(path) => members(&path.members),
        _ => Vec::new(),
    }
}

/// Lays segments from left to right, pairing the brackets on the way.
struct Builder<'a> {
    line: &'a str,
    segments: Vec<Segment>,
    open: Vec<(usize, u8)>,
    pairs: Vec<(usize, usize)>,
}

impl<'a> Builder<'a> {
    fn new(line: &'a str) -> Self {
        Self {
            line,
            segments: Vec::new(),
            open: Vec::new(),
            pairs: Vec::new(),
        }
    }

    /// How far the line is laid out.
    fn laid(&self) -> usize {
        self.segments.last().map_or(0, |last| last.range.end)
    }

    /// Paints the line up to `end`.
    fn push(&mut self, end: usize, paint: Paint) {
        let start = self.laid();
        if start < end {
            let range = start..end;
            self.segments.push(Segment { range, paint });
        }
    }

    fn gap(&mut self, end: usize) {
        self.brackets(self.laid()..end);
        self.push(end, Paint::Plain);
    }

    fn lay(&mut self, range: Range<usize>, paint: Paint) {
        if range.end <= self.laid() {
            // A word that is more than a string says so in a second shape.
            if let Some(last) = self.segments.last_mut()
                && last.range == range
                && last.paint == Paint::Key("shape_string")
            {
                last.paint = paint;
            }
            return;
        }
        self.gap(range.start);
        match paint {
            Paint::Key("shape_signature") => return self.signature(range.end),
            Paint::Key(
                "shape_list"
                | "shape_table"
                | "shape_record"
                | "shape_block"
                | "shape_closure"
                | "shape_match_pattern",
            ) => self.brackets(self.laid()..range.end),
            _ => {}
        }
        self.push(range.end, paint);
    }

    /// Whether the `#` at `at` starts a comment.
    fn is_comment(&self, at: usize) -> bool {
        at == 0 || self.line.as_bytes()[at - 1].is_ascii_whitespace()
    }

    fn brackets(&mut self, range: Range<usize>) {
        let mut at = range.start;
        while at < range.end {
            match self.line.as_bytes()[at] {
                b'#' if self.is_comment(at) => {
                    let comment = self.line[at..range.end].find('\n');
                    at = comment.map_or(range.end, |len| at + len);
                }
                byte => {
                    self.bracket(at, byte);
                    at += 1;
                }
            }
        }
    }

    fn bracket(&mut self, at: usize, byte: u8) {
        let opener = match byte {
            b'{' | b'[' | b'(' => return self.open.push((at, byte)),
            b'}' => b'{',
            b']' => b'[',
            b')' => b'(',
            _ => return,
        };
        if let Some((open, _)) = self.open.pop_if(|(_, open)| *open == opener) {
            self.pairs.push((open, at));
        }
    }

    /// Paints a signature up to `end`, which the parser gives a single shape, by its words.
    fn signature(&mut self, end: usize) {
        /// What the next word of a signature is.
        #[derive(PartialEq)]
        enum Next {
            Name,
            Type,
            Value,
        }
        let ends_word = |c: char| c.is_whitespace() || ",:=?<>()[]".contains(c);

        let (mut angles, mut next) = (0usize, Next::Name);
        while let Some(first) = self.line[self.laid()..end].chars().next() {
            let at = self.laid();
            let rest = &self.line[at..end];
            let (len, key) = match first {
                '#' if self.is_comment(at) => {
                    self.push(at + rest.find('\n').unwrap_or(rest.len()), Paint::Plain);
                    continue;
                }
                '[' | ']' | '(' | ')' => {
                    self.bracket(at, first as u8);
                    (1, "shape_signature")
                }
                '"' | '\'' | '`' => {
                    next = Next::Name;
                    (quoted_len(rest, first), "shape_string")
                }
                '-' if rest.starts_with("->") => {
                    next = Next::Type;
                    (2, "shape_operator")
                }
                '-' if next != Next::Value
                    && rest[1..].starts_with(|c: char| c == '-' || c.is_alphanumeric()) =>
                {
                    let name = rest.trim_start_matches('-');
                    let name = name.find(ends_word).map_or("", |len| &name[len..]);
                    (rest.len() - name.len(), "shape_flag")
                }
                '.' if rest.starts_with("...") => (3, "shape_operator"),
                ':' => {
                    next = Next::Type;
                    (1, "shape_signature")
                }
                '=' => {
                    next = Next::Value;
                    (1, "shape_operator")
                }
                '<' => {
                    angles += 1;
                    (1, "shape_operator")
                }
                '>' => {
                    angles = angles.saturating_sub(1);
                    if angles == 0 {
                        next = Next::Name;
                    }
                    (1, "shape_operator")
                }
                ',' if angles > 0 => (1, "shape_operator"),
                ',' => {
                    next = Next::Name;
                    (1, "shape_signature")
                }
                '?' => (1, "shape_operator"),
                _ if first.is_whitespace() => {
                    (rest.len() - rest.trim_start().len(), "shape_signature")
                }
                _ => {
                    let (word, after) = rest.split_at(rest.find(ends_word).unwrap_or(rest.len()));
                    // `name:`, as a parameter and a column of `record<…>` are named.
                    let is_name = after.trim_start_matches([' ', '\t']).starts_with(':');
                    let key = match next {
                        Next::Value => {
                            next = Next::Name;
                            value_key(word)
                        }
                        Next::Type if !is_name => {
                            if angles == 0 && !after.starts_with('<') {
                                next = Next::Name;
                            }
                            "shape_type"
                        }
                        Next::Name if angles > 0 && !is_name => "shape_type",
                        _ => "shape_signature",
                    };
                    (word.len(), key)
                }
            };
            self.push(at + len, Paint::Key(key));
        }
    }
}

/// How long the string `text` starts with is, from its `quote` to the one that closes it.
fn quoted_len(text: &str, quote: char) -> usize {
    let mut escaped = false;
    text.char_indices()
        .skip(1)
        .find(|&(_, c)| {
            let closes = c == quote && !escaped;
            escaped = quote == '"' && c == '\\' && !escaped;
            closes
        })
        .map_or(text.len(), |(at, _)| at + 1)
}

/// What the default `word` of a parameter is painted as.
fn value_key(word: &str) -> &'static str {
    let digits = word.starts_with(|c: char| c.is_ascii_digit());
    match word {
        "true" | "false" => "shape_bool",
        "null" => "shape_nothing",
        _ if word.starts_with('$') => "shape_variable",
        _ if word.parse::<i64>().is_ok() => "shape_int",
        _ if (digits || word.starts_with(['-', '.'])) && word.parse::<f64>().is_ok() => {
            "shape_float"
        }
        _ if digits => "shape_int",
        _ => "shape_signature",
    }
}
