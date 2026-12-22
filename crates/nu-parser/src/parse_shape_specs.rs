#![allow(clippy::byte_char_slices)]

//! Parsing of type specifications (`SyntaxShape`) and completion `@source`s, shared across `def`,
//! `type`, `let`/`mut`/`const`, and `extern`.

use std::{borrow::Cow, collections::HashSet};

use crate::{
    known_external::KnownExternal,
    literal::{Quoted, bracket_end, closer, code},
    parse_sequence::{
        check_declaration, collect_type_alias_spread_errors, ends_word, is_name_byte, is_separator,
        lists_parameters, non_sequence_spread_error, parameters_in_word, report_unique_errors,
        sequence_of_type_alias, spread_kind_error, type_spread_only,
    },
    parser::parse_value,
};
use nu_protocol::{
    AttachedCompletion, BuiltinTable, CollectionColumns, Completion, DeclId, Delegation, Element,
    ElementKind, FixedColumn, Hole, IntoSpanned, ParseError, Sequence, ShellError, SourceToken,
    Span, Spanned, SyntaxShape, TableRef, TableSource, Type, TypeAliasId, Value,
    engine::{StateWorkingSet, TypeUse},
    eval_const::eval_constant,
};
use nu_utils::NuCow;

/// The words that are built-in types, which a type alias can't be named.
pub const BUILTIN_TYPE_NAMES: &[&[u8]] = &[
    b"any",
    b"binary",
    b"block",
    b"bool",
    b"cell-path",
    b"closure",
    b"datetime",
    b"directory",
    b"duration",
    b"error",
    b"external_arg",
    b"filesize",
    b"float",
    b"glob",
    b"int",
    b"list",
    b"nothing",
    b"number",
    b"oneof",
    b"path",
    b"range",
    b"record",
    b"string",
    b"table",
];

/// Where a type is written, which decides what it may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// On a value: a parameter of a `def`, a `let`, an input or output. The completion language's
    /// sequences are none of its types, and a type alias is what it expands to.
    Value,
    /// The body of a `type`.
    Alias,
    /// A hole or a flag's value, in an `extern` or a sequence.
    Hole,
}

/// Parse the [`Type`] written at `span`, on a value.
pub fn parse_type(working_set: &mut StateWorkingSet, span: Span) -> Type {
    let source = working_set.get_span_contents(span).to_vec();
    let mut reader = Reader::new(working_set, &source, span.start);
    let shape = reader.parse_type(Place::Value).item;
    reader.expect_end(Place::Value);
    shape.to_type()
}

/// Parse the type of a `def`'s parameter, written at `span`, with its completion: the `@completer`
/// after it, or the one its type alias has (`type color = string@[red green]`).
pub(crate) fn parse_parameter_type(
    working_set: &mut StateWorkingSet,
    span: Span,
) -> (SyntaxShape, Option<Completion>) {
    let source = working_set.get_span_contents(span).to_vec();
    let mut reader = Reader::new(working_set, &source, span.start);
    let extern_only = match source.as_slice() {
        [b'[', ..] => Some("Sequence types (`[ … ]`)"),
        [b'.', b'.', b'.', ..] => Some("Variadic flag values (`--files: ...path`)"),
        _ => None,
    };
    if let Some(what) = extern_only {
        (reader.working_set).error(ParseError::ExternOnlySyntax { what, span });
        return (SyntaxShape::Any, None);
    }
    let shape = reader.parse_name_or_generic(Place::Value);
    if reader.peek() != Some(b'@') {
        reader.expect_end(Place::Value);
        let alias = working_set.find_type_alias(&source);
        let completion = alias
            .and_then(|id| shape_completion(working_set, &working_set.get_type_alias(id).shape));
        return (shape, completion);
    }
    reader.pos += 1;
    let at = reader.pos;
    if !reader.read_name().item.is_empty() && matches!(reader.peek(), Some(b'.' | b'(')) {
        let what = "Table sources (`@source.column`)";
        (reader.working_set).error(ParseError::ExternOnlySyntax { what, span });
        return (shape, None);
    }
    let span = reader.span(at, source.len());
    (shape, parse_completer(working_set, span))
}

/// The type `bytes` names when it is built in, without type parameters. Reports `block`.
///
/// A new one also goes in [`BUILTIN_TYPE_NAMES`], so that no alias can take the name.
///
/// NOTE: Does not provide a mapping to every [`SyntaxShape`].
fn builtin_shape(
    working_set: &mut StateWorkingSet,
    bytes: &[u8],
    span: Span,
) -> Option<SyntaxShape> {
    Some(match bytes {
        b"any" => SyntaxShape::Any,
        b"binary" => SyntaxShape::Binary,
        b"block" => {
            working_set.error(ParseError::LabeledErrorWithHelp {
                error: "Blocks are not support as first-class values".into(),
                label: "blocks are not supported as values".into(),
                help: "Use 'closure' instead of 'block'".into(),
                span,
            });
            SyntaxShape::Any
        }
        b"bool" => SyntaxShape::Boolean,
        b"cell-path" => SyntaxShape::CellPath,
        b"closure" => SyntaxShape::Closure(None), //FIXME: Blocks should have known output types
        b"datetime" => SyntaxShape::DateTime,
        b"directory" => SyntaxShape::Directory,
        b"duration" => SyntaxShape::Duration,
        b"error" => SyntaxShape::Error,
        b"external_arg" => SyntaxShape::ExternalArgument,
        b"float" => SyntaxShape::Float,
        b"filesize" => SyntaxShape::Filesize,
        b"glob" => SyntaxShape::GlobPattern,
        b"int" => SyntaxShape::Int,
        b"list" => SyntaxShape::List(Box::new(SyntaxShape::Any)),
        b"nothing" => SyntaxShape::Nothing,
        b"number" => SyntaxShape::Number,
        b"oneof" => SyntaxShape::OneOf(vec![]),
        b"path" => SyntaxShape::Filepath,
        b"range" => SyntaxShape::Range,
        b"record" => SyntaxShape::Record(CollectionColumns::default()),
        b"string" => SyntaxShape::String,
        b"table" => SyntaxShape::Table(CollectionColumns::default()),
        _ => return None,
    })
}

/// Resolve `shape` for Nushell signatures and value annotations: follows `TypeRef`, unwraps
/// `WithCompletion`, and erases completion-language sequences to `SyntaxShape::String`.
pub(crate) fn resolve_for_signature(
    working_set: &StateWorkingSet,
    shape: &SyntaxShape,
) -> SyntaxShape {
    let mut seen = HashSet::new();
    resolve_shape_inner(working_set, shape, &mut seen)
}

fn resolve_shape_inner(
    working_set: &StateWorkingSet,
    shape: &SyntaxShape,
    seen: &mut HashSet<TypeAliasId>,
) -> SyntaxShape {
    let map_cols = |cols: &CollectionColumns<SyntaxShape>, seen: &mut HashSet<TypeAliasId>| {
        cols.iter()
            .map(|(k, s)| (k.clone(), resolve_shape_inner(working_set, s, seen)))
            .collect()
    };
    let map_vec = |shapes: &[SyntaxShape], seen: &mut HashSet<TypeAliasId>| {
        shapes
            .iter()
            .map(|s| resolve_shape_inner(working_set, s, seen))
            .collect()
    };
    match shape {
        SyntaxShape::TypeRef(id) => {
            if !seen.insert(*id) {
                return SyntaxShape::String;
            }
            let res =
                resolve_shape_inner(working_set, &working_set.get_type_alias(*id).shape, seen);
            seen.remove(id);
            res
        }
        SyntaxShape::WithCompletion(inner, _) => resolve_shape_inner(working_set, inner, seen),
        SyntaxShape::Sequence(_) | SyntaxShape::Text => SyntaxShape::String,
        SyntaxShape::List(inner) => {
            SyntaxShape::List(Box::new(resolve_shape_inner(working_set, inner, seen)))
        }
        SyntaxShape::Record(cols) => SyntaxShape::Record(map_cols(cols, seen)),
        SyntaxShape::Table(cols) => SyntaxShape::Table(map_cols(cols, seen)),
        SyntaxShape::OneOf(shapes) => SyntaxShape::OneOf(map_vec(shapes, seen)),
        SyntaxShape::Closure(Some(shapes)) => SyntaxShape::Closure(Some(map_vec(shapes, seen))),
        SyntaxShape::Keyword(kw, inner) => SyntaxShape::Keyword(
            kw.clone(),
            Box::new(resolve_shape_inner(working_set, inner, seen)),
        ),
        other => other.clone(),
    }
}

/// The completion attached directly to `shape`, following [`SyntaxShape::TypeRef`] aliases.
pub(crate) fn shape_completion<'a>(
    working_set: &'a StateWorkingSet<'a>,
    mut shape: &'a SyntaxShape,
) -> Option<Completion> {
    let mut seen = HashSet::new();
    loop {
        match shape {
            SyntaxShape::WithCompletion(_, completion) => return Some(completion.item.clone()),
            SyntaxShape::TypeRef(id) if seen.insert(*id) => {
                shape = &working_set.get_type_alias(*id).shape;
            }
            _ => return None,
        }
    }
}

/// Whether `shape` is or resolves to a completion-language [`Sequence`].
pub(crate) fn resolves_to_sequence(working_set: &StateWorkingSet, shape: &SyntaxShape) -> bool {
    fn check(ws: &StateWorkingSet, s: &SyntaxShape, seen: &mut HashSet<TypeAliasId>) -> bool {
        match s {
            SyntaxShape::Sequence(_) => true,
            SyntaxShape::TypeRef(id) => {
                seen.insert(*id) && check(ws, &ws.get_type_alias(*id).shape, seen)
            }
            other => {
                let mut found = false;
                other.visit_children(|child| found |= check(ws, child, seen));
                found
            }
        }
    }
    check(working_set, shape, &mut HashSet::new())
}

/// Handles the specification of custom completions with `type@completer`.
///
/// Plain word lists (`@[true false null]`, no `{`, `(`, `$`) offer their words as written;
/// lists with records/variables/expressions and command names evaluate as Nushell constants.
fn parse_completer(working_set: &mut StateWorkingSet, span: Span) -> Option<Completion> {
    let source = working_set.get_span_contents(span).to_vec();
    if is_word_list(&source) {
        let (words, _) = Reader::new(working_set, &source, span.start).read_word_list();
        return Some(Completion::List(NuCow::Owned(words)));
    }

    let error_count = working_set.parse_errors.len();
    let expr = parse_value(
        working_set,
        span,
        &SyntaxShape::OneOf(vec![
            SyntaxShape::List(Box::new(SyntaxShape::String)),
            SyntaxShape::String,
        ]),
        None,
    );

    if working_set.parse_errors.len() > error_count {
        return None;
    }

    let val = match eval_constant(working_set, &expr) {
        Ok(val) => val,
        Err(e) => {
            working_set.error(e.wrap(working_set, span));
            return None;
        }
    };

    let completion = match val {
        // Static list completions
        Value::List { vals, .. } => vals
            .into_iter()
            .map(|val| {
                let span = val.span();
                match val {
                    // TODO: currently `Completion::List` only supports simple string suggestions,
                    // but it will likely support description and style properties as well.
                    //
                    // For that reason records with a "value" field are accepted. So one can use
                    // choose to use "full"/record suggestions even if they get no benefit from
                    // that *not*, and when support for the other properties land their completions
                    // will improve without any extra intervention.
                    Value::Record { val, .. } => val
                        .get("value")
                        .ok_or(ShellError::CantFindColumn {
                            col_name: "value".into(),
                            span,
                            src_span: span,
                        })
                        .and_then(Value::coerce_str)
                        .map(Cow::into_owned),
                    val => val.coerce_into_string(),
                }
            })
            .collect::<Result<Vec<_>, ShellError>>()
            .map_err(|err| err.wrap(working_set, span))
            .map(|vals| Completion::List(NuCow::Owned(vals))),

        // Command completions
        Value::String { val, .. } => working_set
            .find_command_decl(val.as_bytes(), span, &[])
            .map(Completion::Command)
            .ok_or(ParseError::UnknownCommand(span)),

        val => Err(ParseError::OperatorUnsupportedType {
            op: "parameter completer",
            unsupported: val.get_type(),
            op_span: Span::new(span.start.saturating_sub(1), span.start),
            unsupported_span: span,
            help: Some(
                "\
                    the completer can only be a\n\
                    - string (name of a command)\n\
                    - list of items with simple string representations\
                ",
            ),
        }),
    };

    match completion {
        Ok(completion) => Some(completion),
        Err(err) => {
            working_set.error(err);
            None
        }
    }
}

/// Whether `source` is a list of plain words, `[true false "a b"]`, with nothing outside its
/// strings to evaluate (`{`, `(`, `$`).
fn is_word_list(source: &[u8]) -> bool {
    source.starts_with(b"[")
        && bracket_end(source) == Some(source.len())
        && !code(source).any(|(_, byte)| matches!(byte, b'{' | b'(' | b'$'))
}

/// Reads types, `@source`s, sequences, and extern bodies byte by byte from one text.
pub(crate) struct Reader<'t, 'a, 'b> {
    pub(crate) working_set: &'a mut StateWorkingSet<'b>,
    pub(crate) src: &'t [u8],
    /// Where `src` starts among the sources of `working_set`.
    pub(crate) base: usize,
    pub(crate) pos: usize,
}

type SourceTokens = Vec<(Span, SourceToken)>;

struct SourceWord<'t> {
    text: Cow<'t, str>,
    span: Span,
    is_flag: bool,
    list: Option<(Vec<String>, SourceTokens)>,
}

impl<'t, 'a, 'b> Reader<'t, 'a, 'b> {
    pub(crate) fn new(
        working_set: &'a mut StateWorkingSet<'b>,
        src: &'t [u8],
        base: usize,
    ) -> Self {
        Self {
            working_set,
            src,
            base,
            pos: 0,
        }
    }

    pub(crate) fn peek(&self) -> Option<u8> {
        self.peek_at(self.pos)
    }

    pub(crate) fn peek_at(&self, at: usize) -> Option<u8> {
        self.src.get(at).copied()
    }

    pub(crate) fn rest(&self) -> &'t [u8] {
        &self.src[self.pos.min(self.src.len())..]
    }

    /// The string that begins here, if one does.
    pub(crate) fn quoted(&self) -> Option<Quoted<'t>> {
        Quoted::read(self.rest())
    }

    pub(crate) fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.base + start, self.base + end)
    }

    pub(crate) fn text(&self, start: usize, end: usize) -> Cow<'t, str> {
        let end = end.min(self.src.len());
        String::from_utf8_lossy(&self.src[start.min(end)..end])
    }

    pub(crate) fn spanned(&self, start: usize, end: usize) -> Spanned<String> {
        Spanned {
            item: self.text(start, end).into_owned(),
            span: self.span(start, end),
        }
    }

    /// Report that `what` was expected where the reader is.
    fn expected(&mut self, what: &'static str) {
        let span = self.span(self.pos, self.pos);
        self.working_set.error(ParseError::Expected(what, span));
    }

    pub(crate) fn invalid(
        &mut self,
        message: &str,
        label: &str,
        start: usize,
        end: usize,
        help: &str,
    ) {
        let help = (!help.is_empty()).then(|| help.to_string());
        let span = self.span(start, end.max(start));
        self.working_set.error(ParseError::InvalidSequence(
            message.into(),
            span,
            label.into(),
            help,
        ));
    }

    pub(crate) fn skip_spaces(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    pub(crate) fn skip_whitespace(&mut self) {
        while self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    /// Skip whitespace, commas and comments, returning `(comment, standalone_line)` pairs for
    /// the comments that describe what came before them: those up to a blank line.
    pub(crate) fn skip_trivia(&mut self) -> Vec<(Cow<'t, str>, bool)> {
        let (mut comments, mut newlines) = (vec![], 0);
        loop {
            match self.peek() {
                Some(b) if is_separator(b) => {
                    newlines += usize::from(b == b'\n');
                    self.pos += 1;
                }
                Some(b'#') => {
                    let start = self.pos;
                    let standalone = self.src[..start]
                        .rsplit(|b| *b == b'\n')
                        .next()
                        .is_some_and(|line| line.iter().all(u8::is_ascii_whitespace));
                    while self.peek().is_some_and(|b| b != b'\n') {
                        self.pos += 1;
                    }
                    if newlines < 2 {
                        let comment = self.src[start + 1..self.pos].trim_ascii();
                        comments.push((String::from_utf8_lossy(comment), standalone));
                        newlines = 0;
                    }
                }
                _ => return comments,
            }
        }
    }

    /// Report anything but whitespace, commas and comments that is left after what was read at
    /// `place`.
    fn expect_end(&mut self, place: Place) {
        self.skip_whitespace();
        if self.pos < self.src.len() {
            let extra = self.span(self.pos, self.src.len());
            match place {
                Place::Value => self.extra_characters(extra),
                _ => self.working_set.error(ParseError::ExtraTokens(extra)),
            }
        }
    }

    /// Report `span` as written after a whole value's type, as `>extra` is in
    /// `record<a: int> >extra`, whether a space comes before it or not.
    fn extra_characters(&mut self, span: Span) {
        self.working_set.error(ParseError::LabeledError(
            "Extra characters in the parameter name".into(),
            "extra characters".into(),
            span,
        ));
    }

    pub(crate) fn read_name(&mut self) -> Spanned<&'t [u8]> {
        let (start, rest) = (self.pos, self.rest());
        let len = rest.iter().take_while(|b| is_name_byte(**b)).count();
        self.pos += len;
        Spanned {
            item: &rest[..len],
            span: self.span(start, self.pos),
        }
    }

    /// The name of a column or a field, which ends before `end`: a string, or any word up to
    /// `:`. Empty when none is here.
    fn read_key(&mut self, end: usize) -> Option<Spanned<Cow<'t, str>>> {
        if let Some(quoted) = self.quoted() {
            return self.read_quoted(quoted);
        }
        let start = self.pos;
        while self.pos < end && !matches!(self.peek(), Some(b':')) && !ends_word(self.peek()) {
            self.pos += 1;
        }
        let span = self.span(start, self.pos);
        if matches!(self.src.get(start), Some(b'$' | b'(' | b'[' | b'{')) {
            self.working_set.error(ParseError::LabeledError(
                "annotation key not string".into(),
                "must be a string".into(),
                span,
            ));
            return None;
        }
        Some(self.text(start, self.pos).into_spanned(span))
    }

    /// Advance by one character, or by one byte that is none.
    pub(crate) fn advance_char(&mut self) {
        let continues = |b: &&u8| **b & 0b1100_0000 == 0b1000_0000;
        let rest = self.rest().iter().skip(1);
        self.pos += usize::from(self.peek().is_some()) + rest.take_while(continues).count();
    }

    /// The index just past the quote or bracket that closes the one at `open`.
    pub(crate) fn closing(&self, open: usize) -> Option<usize> {
        let text = &self.src[open.min(self.src.len())..];
        let len = match Quoted::read(text) {
            Some(quoted) => quoted.closed.then(|| quoted.len()),
            None => bracket_end(text),
        };
        len.map(|len| open + len)
    }

    pub(crate) fn skip_completer_token(&mut self) {
        if self.peek() == Some(b'@') {
            self.pos += 1;
            self.skip_to_type_end();
        }
    }

    pub(crate) fn reject_trailing_completer(&mut self, target: &str, help: &str) {
        if self.peek() == Some(b'@') {
            let start = self.pos;
            self.skip_completer_token();
            self.invalid(
                &format!("Cannot attach `@source` to {target}"),
                "not a single typed hole",
                start,
                self.pos,
                help,
            );
        }
    }

    /// The index just past the quote or bracket that closes the one at `open`. When none does,
    /// the end of the text, and the opening is reported unclosed.
    pub(crate) fn end_or_report(&mut self, open: usize) -> usize {
        if let Some(end) = self.closing(open) {
            return end;
        }
        let closer = match (Quoted::read(&self.src[open..]), closer(self.src[open])) {
            (Some(quoted), _) => quoted.closer(),
            (None, Some(closer)) => char::from(closer).to_string(),
            (None, None) => return open + 1,
        };
        let len = self.src.len();
        let (open_span, end) = (self.span(open, open + 1), self.span(len, len));
        self.working_set
            .error(ParseError::unclosed(closer, open_span, end));
        len
    }

    /// The inside's end and the outside's end of the bracket opened at `open`; both are the end
    /// of the text when it is not closed (and reported).
    pub(crate) fn bracket_bounds(&mut self, open: usize) -> (usize, usize) {
        match self.closing(open) {
            Some(end) => (end - 1, end),
            None => {
                let end = self.end_or_report(open);
                (end, end)
            }
        }
    }

    /// Read `quoted`, the string here, as what it says and where its contents are.
    pub(crate) fn read_quoted(&mut self, quoted: Quoted<'t>) -> Option<Spanned<Cow<'t, str>>> {
        let (open, body) = (self.pos, quoted.body_range());
        self.pos = self.end_or_report(open);
        if !quoted.closed {
            return None;
        }
        let span = self.span(open + body.start, open + body.end);
        let (item, error) = quoted.text(span);
        if let Some(error) = error {
            self.working_set.error(error);
        }
        Some(Spanned { item, span })
    }

    /// Read `[ … ]` as plain words (unquoting quoted items) alongside highlighting token spans.
    pub(crate) fn read_word_list(&mut self) -> (Vec<String>, SourceTokens) {
        let open = self.pos;
        let (inner_end, end) = self.bracket_bounds(open);
        let mut tokens = vec![(self.span(open, open + 1), SourceToken::List)];
        self.pos += 1;
        let mut items = vec![];
        loop {
            self.skip_trivia();
            if self.pos >= inner_end {
                break;
            }
            let start = self.pos;
            let word = if let Some(quoted) = self.quoted() {
                let Some(text) = self.read_quoted(quoted) else {
                    break;
                };
                text.item
            } else {
                while self.pos < inner_end && !self.peek().is_some_and(is_separator) {
                    self.pos += 1;
                }
                self.text(start, self.pos)
            };
            tokens.push((self.span(start, self.pos), SourceToken::String));
            items.push(word.into_owned());
        }
        if inner_end < end {
            tokens.push((self.span(inner_end, end), SourceToken::List));
        }
        self.pos = end;
        (items, tokens)
    }

    /// A type, with the types a `|` joins to it: `string@$FORMATS | string` offers the constant's
    /// values and takes any other word. Wherever a type is written, a `|` and another type go on
    /// with it; between parameters, or the parts of a sequence, a `|` separates alternatives.
    pub(crate) fn parse_type(&mut self, place: Place) -> Spanned<SyntaxShape> {
        self.parse_union(|reader| reader.parse_shape(place))
    }

    /// The types `member` reads, joined by `|`: one is itself, sequences are one sequence of
    /// their alternatives (`["asc"] | ["desc"]` is `["asc" | "desc"]`), and others a `oneof`.
    pub(crate) fn parse_union(
        &mut self,
        mut member: impl FnMut(&mut Self) -> Spanned<SyntaxShape>,
    ) -> Spanned<SyntaxShape> {
        let first = member(self);
        let (start, mut end) = (first.span.start, first.span.end);
        let (mut members, mut pipes) = (vec![first.item], vec![]);
        loop {
            let save = self.pos;
            self.skip_whitespace();
            if self.peek() != Some(b'|') {
                self.pos = save;
                break;
            }
            let pipe = self.span(self.pos, self.pos + 1);
            self.pos += 1;
            self.skip_whitespace();
            if !self.at_type() {
                self.pos = save;
                break;
            }
            let next = member(self);
            end = next.span.end;
            members.push(next.item);
            pipes.push(pipe);
        }
        let span = Span::new(start, end);
        if members.len() == 1 {
            let item = members.pop().unwrap_or(SyntaxShape::Any);
            return Spanned { item, span };
        }
        let sequences: Option<Vec<Sequence>> = (members.iter())
            .map(|member| match member {
                SyntaxShape::Sequence(sequence) => Some((**sequence).clone()),
                _ => None,
            })
            .collect();
        let item = match sequences {
            Some(sequences) => {
                let mut joined = Sequence {
                    branches: vec![],
                    pipes,
                    span,
                    words: false,
                };
                for sequence in sequences {
                    joined.branches.extend(sequence.branches);
                    joined.pipes.extend(sequence.pipes);
                }
                SyntaxShape::Sequence(Box::new(joined))
            }
            None => SyntaxShape::OneOf(members),
        };
        Spanned { item, span }
    }

    /// Whether a type begins here: a sequence, or a name of a type that names no parameter
    /// (`name:`, `name?:`), so that `(--quiet | --level: string | count: int)` reads `count` as
    /// the third alternative.
    fn at_type(&mut self) -> bool {
        if self.peek() == Some(b'[') {
            return true;
        }
        let start = self.pos;
        let name = self.read_name().item;
        let names_parameter = matches!(self.peek(), Some(b':' | b'?'));
        self.pos = start;
        !names_parameter
            && (BUILTIN_TYPE_NAMES.contains(&name)
                || name == b"text"
                || self.working_set.find_type_alias(name).is_some()
                || self.working_set.find_type_predecls(name).next().is_some()
                || self.working_set.find_custom_type(name))
    }

    /// Parse a type and any trailing `@source`, which one on a value has after the whole of it.
    pub(crate) fn parse_shape(&mut self, place: Place) -> Spanned<SyntaxShape> {
        let start = self.pos;
        let shape = match self.peek() {
            Some(b'[') if place != Place::Value => {
                SyntaxShape::Sequence(Box::new(self.parse_bracketed()))
            }
            _ => self.parse_name_or_generic(place),
        };
        let (at, span) = (self.pos, self.span(start, self.pos));
        let item = if self.peek() != Some(b'@') {
            shape
        } else if place == Place::Value {
            self.skip_completer_token();
            let span = self.span(start, self.pos);
            self.working_set.error(ParseError::LabeledErrorWithHelp {
                error: "Unexpected custom completer in type spec".into(),
                label: "Type specifications do not support custom completers".into(),
                help: "A custom completer goes after the whole parameter type, as in \
                       `bar: oneof<string>@baz`"
                    .into(),
                span,
            });
            self.working_set.error(ParseError::UnknownType(span));
            SyntaxShape::Any
        } else if matches!(shape, SyntaxShape::OneOf(_)) {
            self.skip_completer_token();
            self.invalid(
                "A source after a whole union",
                "a source goes on the type whose values it lists",
                at,
                self.pos,
                "write it on that type, `int | string@[auto max]`; `string@[auto max] | string` \
                 also takes any other word",
            );
            shape
        } else if let Some((item, tokens)) = self.parse_source() {
            let attached = AttachedCompletion {
                item,
                span: self.span(at, self.pos),
                tokens,
            };
            SyntaxShape::WithCompletion(Box::new(shape), Box::new(attached))
        } else {
            shape
        };
        Spanned { item, span }
    }

    /// Whether a type ends here.
    fn ends_type(&self) -> bool {
        self.peek()
            .is_none_or(|b| is_separator(b) || matches!(b, b'>' | b'@' | b'|'))
    }

    fn skip_to_type_end(&mut self) {
        while !self.ends_type() {
            self.pos = self.end_or_report(self.pos);
        }
    }

    /// `int`, `list<int>`: a type without the `@source` after it.
    fn parse_name_or_generic(&mut self, place: Place) -> SyntaxShape {
        let start = self.pos;
        let name = self.read_name();
        let generic = self.peek() == Some(b'<');
        // A value's type is a whole word, which a `,` alone is too; a hole's ends where the next
        // part of its word begins.
        let stray = name.item.is_empty() && self.peek() == Some(b',');
        if place == Place::Value && !generic && (stray || !self.ends_type()) {
            self.pos += usize::from(stray);
            self.skip_to_type_end();
            let span = self.span(start, self.pos);
            self.working_set.error(ParseError::UnknownType(span));
            return SyntaxShape::Any;
        }
        if name.item.is_empty() {
            self.expected("type");
            return SyntaxShape::Any;
        }
        if !generic {
            return self.resolve_name(name, place);
        }
        let shape = self.parse_generic(name, place);
        if place == Place::Value && !self.ends_type() {
            let extra = self.pos;
            self.skip_to_type_end();
            let span = self.span(extra, self.pos);
            self.extra_characters(span);
        }
        shape
    }

    fn resolve_name(&mut self, name: Spanned<&[u8]>, place: Place) -> SyntaxShape {
        let Spanned { item: name, span } = name;
        if place != Place::Value && name == b"text" {
            return SyntaxShape::Text;
        }
        if let Some(shape) = builtin_shape(self.working_set, name, span) {
            return shape;
        }
        if let Some(id) = (self.working_set.find_type_alias(name))
            .or_else(|| self.working_set.importer_type_alias(name, span))
        {
            let shape = &self.working_set.get_type_alias(id).shape;
            if place == Place::Value {
                return resolve_for_signature(self.working_set, shape);
            }
            if place == Place::Alias && !shape.has_completion_syntax() {
                return shape.clone();
            }
            if type_spread_only(self.working_set, id) {
                self.working_set.error(ParseError::InvalidSequence(
                    "A list of parameters as a type".into(),
                    span,
                    "its `name?:`, `...name:` or `--` go at the top of an extern".into(),
                    Some(
                        "spread it there, `extern x [...name]`, rather than typing a word with it"
                            .into(),
                    ),
                ));
            }
            return SyntaxShape::TypeRef(id);
        }
        // Plugin-defined custom value types, such as `polars_dataframe`, take no type parameters.
        if self.working_set.find_custom_type(name) {
            return SyntaxShape::Custom(String::from_utf8_lossy(name).into());
        }
        // A `type` statement for this name further on, recorded with the predeclarations, makes
        // this a use before the definition, or a use inside it.
        let predecl = (self.working_set.find_type_predecls(name))
            .find(|(_, definition)| definition.end > span.start);
        let text = || String::from_utf8_lossy(name).into_owned();
        let error = match (predecl, place) {
            (Some((id, _)), Place::Hole) => return SyntaxShape::TypeRef(id),
            (Some((id, definition)), Place::Alias) => {
                (self.working_set).record_forward_type_ref(id, TypeUse::Shape, span, definition);
                return SyntaxShape::TypeRef(id);
            }
            (Some((_, definition)), Place::Value) if definition.contains_span(span) => {
                ParseError::TypeAliasSelfReference(text(), span)
            }
            (Some((_, definition)), Place::Value) => {
                ParseError::TypeAliasUsedBeforeDefinition(text(), span, definition)
            }
            (None, _) => ParseError::UnknownType(span),
        };
        self.working_set.error(error);
        SyntaxShape::Any
    }

    /// `list<T>`, `record<k: T, …>`, `table<k: T, …>`, `oneof<…>`, or an error.
    fn parse_generic(&mut self, name: Spanned<&[u8]>, place: Place) -> SyntaxShape {
        let open = self.pos;
        let (inner_end, end) = self.bracket_bounds(open);
        self.pos += 1;
        let shape = match name.item {
            b"list" => {
                let mut items = self.parse_types(inner_end, place);
                if items.len() > 1 {
                    let span = self.span(open + 1, inner_end);
                    self.working_set.error(ParseError::LabeledError(
                        "expected a single type parameter".into(),
                        "only one parameter allowed".into(),
                        span,
                    ));
                    items.clear();
                }
                SyntaxShape::List(Box::new(items.pop().unwrap_or(SyntaxShape::Any)))
            }
            b"oneof" => SyntaxShape::OneOf(self.parse_types(inner_end, place)),
            b"record" => SyntaxShape::Record(self.parse_columns(inner_end, place)),
            b"table" => SyntaxShape::Table(self.parse_columns(inner_end, place)),
            name_bytes => {
                let known = self.working_set.find_type_alias(name_bytes).is_some()
                    || (self.working_set.find_type_predecls(name_bytes).next()).is_some();
                let params = self.span(open, end);
                self.working_set.error(if known {
                    let name = String::from_utf8_lossy(name_bytes).into_owned();
                    ParseError::TypeAliasWithParams(name, params)
                } else {
                    ParseError::UnknownType(name.span.merge(params))
                });
                SyntaxShape::Any
            }
        };
        self.pos = end;
        shape
    }

    /// The types up to `end`, those of a `list<…>` or a `oneof<…>`.
    fn parse_types(&mut self, end: usize, place: Place) -> Vec<SyntaxShape> {
        let mut types = vec![];
        loop {
            self.skip_trivia();
            let start = self.pos;
            if start >= end {
                return types;
            }
            types.push(self.parse_type(place).item);
            if self.pos == start {
                return types;
            }
        }
    }

    /// The `name: TYPE` pairs up to `end`, those of a `record<…>` or a `table<…>`. A name without
    /// a type is of any.
    fn parse_columns(&mut self, end: usize, place: Place) -> CollectionColumns<SyntaxShape> {
        let mut columns = vec![];
        loop {
            self.skip_trivia();
            if self.pos >= end {
                break;
            }
            let Some(key) = self.read_key(end) else {
                break;
            };
            let key_end = self.pos;
            self.skip_whitespace();
            let typed = self.pos < end && self.peek() == Some(b':');
            let apart = self.pos >= end || self.pos > key_end || self.peek() == Some(b',');
            if key.item.is_empty() || !(typed || apart) {
                self.expected("`key: type` in record<…>");
                break;
            }
            let shape = if typed {
                let colon = self.span(self.pos, self.pos + 1);
                self.pos += 1;
                self.skip_whitespace();
                if self.pos >= end {
                    self.working_set
                        .error(ParseError::Expected("type after colon", colon));
                    break;
                }
                self.parse_type(place).item
            } else {
                SyntaxShape::Any
            };
            columns.push((key.item.into_owned(), shape));
        }
        columns.into()
    }

    // --- `@source` parsing ---

    /// Parse the `@source` here into what it offers, and how its parts are highlighted.
    pub(crate) fn parse_source(&mut self) -> Option<(Completion, SourceTokens)> {
        let at = self.pos;
        self.pos += 1;
        let start = self.pos;
        match self.peek() {
            Some(b'$') => self.parse_const_source(),
            Some(b'(') => self.parse_delegation(),
            _ if self.peek() == Some(b'[') || self.quoted().is_some() => {
                let closed = self.closing(start);
                if closed.is_some_and(|end| is_word_list(&self.src[start..end])) {
                    let (words, tokens) = self.read_word_list();
                    return Some((Completion::List(NuCow::Owned(words)), tokens));
                }
                self.pos = self.end_or_report(start);
                closed?;
                let span = self.span(start, self.pos);
                parse_completer(self.working_set, span).map(|c| (c, vec![]))
            }
            Some(b) if is_name_byte(b) => self.parse_named_source().map(|c| (c, vec![])),
            _ => {
                let span = self.span(at, self.pos);
                self.working_set
                    .error(ParseError::Expected("completion source after `@`", span));
                None
            }
        }
    }

    /// `.column` and `(column: value, …)`, after the name of a table.
    fn parse_projection(&mut self) -> (Option<Spanned<String>>, Vec<FixedColumn>) {
        let mut column = None;
        if self.peek() == Some(b'.') {
            self.pos += 1;
            column = match self.quoted() {
                Some(quoted) => self
                    .read_quoted(quoted)
                    .map(|name| name.map(Cow::into_owned)),
                None => Some(self.read_name().map(lossy)),
            }
            .filter(|name| !name.item.is_empty());
            if column.is_none() {
                self.expected("column name after `.`");
            }
        }
        let fixed = if self.peek() == Some(b'(') {
            self.parse_fixed()
        } else {
            vec![]
        };
        (column, fixed)
    }

    fn parse_fixed(&mut self) -> Vec<FixedColumn> {
        let (inner_end, end) = self.bracket_bounds(self.pos);
        self.pos += 1;
        let mut fixed = vec![];
        loop {
            self.skip_trivia();
            if self.pos >= inner_end {
                break;
            }
            let Some(column) = self.read_key(inner_end) else {
                break;
            };
            self.skip_spaces();
            if column.item.is_empty() || self.peek() != Some(b':') {
                self.expected("`column: value`");
                break;
            }
            self.pos += 1;
            self.skip_spaces();
            let value = if let Some(quoted) = self.quoted() {
                let Some(text) = self.read_quoted(quoted) else {
                    break;
                };
                text.map(Cow::into_owned)
            } else {
                let start = self.pos;
                while self.pos < inner_end && !ends_word(self.peek()) {
                    self.pos += 1;
                }
                self.spanned(start, self.pos)
            };
            if value.item.is_empty() {
                self.working_set
                    .error(ParseError::Expected("a value", value.span));
                break;
            }
            fixed.push(FixedColumn {
                column: column.map(Cow::into_owned),
                value,
            });
        }
        self.pos = end;
        fixed
    }

    fn parse_named_source(&mut self) -> Option<Completion> {
        let Spanned {
            item: name,
            span: name_span,
        } = self.read_name();
        let (column, fixed) = self.parse_projection();
        let plain = column.is_none() && fixed.is_empty();
        if plain {
            match name {
                b"command" => {
                    return Some(Completion::Delegation(Delegation::Command {
                        until: vec![],
                        repeat: false,
                        placeholder: None,
                    }));
                }
                b"remote" => {
                    return Some(Completion::Delegation(Delegation::Remote {
                        destination: None,
                    }));
                }
                _ => {}
            }
        }
        let provider = self.working_set.find_decl(name).filter(|&id| {
            !self.working_set.get_decl(id).is_known_external()
                || BuiltinTable::from_name(name).is_none()
        });
        let table = if let Some(decl_id) = provider {
            // A command is asked as a completer is, unless it is a provider, whose rows are kept:
            // one that says when they go stale (`@refresh`) or answers with a table, of which a
            // hole without a column reads the one named like it, or `value`.
            if plain && !is_provider(self.working_set, decl_id) {
                return Some(Completion::Command(decl_id));
            }
            TableRef::Provider(decl_id)
        } else if let Some(builtin) = BuiltinTable::from_name(name) {
            TableRef::Builtin(builtin)
        } else {
            self.working_set
                .error(ParseError::UnknownCommand(name_span));
            return None;
        };
        let source = TableSource {
            table,
            table_span: name_span,
            var_id: None,
            column,
            fixed,
        };
        check_columns(self.working_set, &source);
        Some(Completion::Table(Box::new(source)))
    }

    fn parse_const_source(&mut self) -> Option<(Completion, SourceTokens)> {
        let start = self.pos;
        self.pos += 1;
        self.read_name();
        let name_end = self.pos;
        let (name, name_span) = (&self.src[start..name_end], self.span(start, name_end));
        let (column, fixed) = self.parse_projection();
        let binding = self.working_set.find_variable(name).and_then(|var_id| {
            self.working_set
                .get_variable(var_id)
                .const_val
                .clone()
                .map(|val| (var_id, val))
        });
        let Some((var_id, value)) = binding.map(|(id, value)| (id, record_as_table(value))) else {
            self.invalid(
                "Not a constant",
                "a table source must be known when the declaration is parsed",
                start,
                name_end,
                "declare it with `const`",
            );
            return None;
        };
        if column.is_none()
            && fixed.is_empty()
            && let Value::List { vals, .. } = &value
            && !vals.iter().any(|v| matches!(v, Value::Record { .. }))
        {
            return match vals.iter().map(Value::coerce_string).collect() {
                Ok(words) => Some((
                    Completion::List(NuCow::Owned(words)),
                    vec![(name_span, SourceToken::Variable(var_id))],
                )),
                Err(err) => {
                    self.working_set
                        .error(err.wrap(self.working_set, name_span));
                    None
                }
            };
        }
        let source = TableSource {
            table: TableRef::Const(Box::new(value)),
            table_span: name_span,
            var_id: Some(var_id),
            column,
            fixed,
        };
        check_columns(self.working_set, &source);
        Some((Completion::Table(Box::new(source)), vec![]))
    }

    fn read_source_words(&mut self, inner_end: usize, end: usize) -> Vec<SourceWord<'t>> {
        let mut words = vec![];
        self.pos += 1;
        loop {
            self.skip_whitespace();
            if self.pos >= inner_end {
                break;
            }
            let start = self.pos;
            let (mut is_flag, mut list) = (false, None);
            let text = if let Some(quoted) = self.quoted() {
                let Some(text) = self.read_quoted(quoted) else {
                    break;
                };
                text.item
            } else if self.peek() == Some(b'[') {
                list = Some(self.read_word_list());
                self.text(start, self.pos)
            } else {
                is_flag = self.peek() == Some(b'-');
                while self.pos < inner_end && !self.peek().is_some_and(|b| b.is_ascii_whitespace())
                {
                    self.pos += 1;
                }
                self.text(start, self.pos)
            };
            words.push(SourceWord {
                text,
                span: self.span(start, self.pos),
                is_flag,
                list,
            });
        }
        self.pos = end;
        words
    }

    /// `(command …)`, `(argv-of …)`, `(script …)`, `(remote …)`.
    fn parse_delegation(&mut self) -> Option<(Completion, SourceTokens)> {
        let open = self.pos;
        let (inner_end, end) = self.bracket_bounds(open);
        let words = self.read_source_words(inner_end, end);
        let Some((head, args)) = words.split_first() else {
            self.invalid("An empty source", "", open, end, "");
            return None;
        };
        let mut tokens = vec![(head.span, SourceToken::Keyword)];
        for w in args {
            if let Some((_, list_tokens)) = &w.list {
                tokens.extend_from_slice(list_tokens);
            } else {
                tokens.push((
                    w.span,
                    if w.is_flag {
                        SourceToken::Flag
                    } else {
                        SourceToken::String
                    },
                ));
            }
        }
        let spanned = |w: &SourceWord| Spanned {
            item: w.text.to_string(),
            span: w.span,
        };
        let unexpected = |reader: &mut Self, w: &SourceWord| {
            reader.working_set.error(ParseError::InvalidSequence(
                format!("Unexpected `{}` in `({} …)`", w.text, head.text),
                w.span,
                "not understood here".into(),
                None,
            ));
        };
        let completion = match &*head.text {
            "command" => {
                let (mut until, mut repeat, mut placeholder) = (vec![], false, None);
                let mut iter = args.iter();
                while let Some(w) = iter.next() {
                    match &*w.text {
                        "--until" => match iter.next() {
                            Some(val) => {
                                until = val.list.as_ref().map_or_else(
                                    || vec![val.text.to_string()],
                                    |(items, _)| items.clone(),
                                )
                            }
                            None => unexpected(self, w),
                        },
                        "--placeholder" => match iter.next() {
                            Some(val) => placeholder = Some(val.text.to_string()),
                            None => unexpected(self, w),
                        },
                        "--repeat" => repeat = true,
                        _ => unexpected(self, w),
                    }
                }
                Completion::Delegation(Delegation::Command {
                    until,
                    repeat,
                    placeholder,
                })
            }
            "argv-of" => {
                let Some(cmd) = args.first().filter(|w| !w.text.starts_with('-')) else {
                    self.invalid(
                        "`(argv-of …)` needs a command",
                        "",
                        open,
                        end,
                        r#"`(argv-of ld --split ",")`"#,
                    );
                    return None;
                };
                // The extern is looked for where the words are completed: it may be another
                // module's, loaded once a line needs it (`delta` hands words to `git log`).
                let mut split = None;
                let mut rest = args[1..].iter();
                // Only `--split` takes the word after it: another word is unexpected alone.
                while let Some(w) = rest.next() {
                    match (w.text == "--split").then(|| rest.next()) {
                        Some(Some(by)) => split = Some(by.text.to_string()),
                        _ => unexpected(self, w),
                    }
                }
                Completion::Delegation(Delegation::ArgvOf {
                    command: spanned(cmd),
                    split,
                })
            }
            "script" => match args {
                [shell] => Completion::Delegation(Delegation::Script {
                    shell: spanned(shell),
                }),
                _ => {
                    self.invalid("`(script …)` takes a shell", "", open, end, "`(script sh)`");
                    return None;
                }
            },
            "remote" => match args {
                [] => Completion::Delegation(Delegation::Remote { destination: None }),
                [dest] => Completion::Delegation(Delegation::Remote {
                    destination: Some(spanned(dest)),
                }),
                [_, extra, ..] => {
                    unexpected(self, extra);
                    return None;
                }
            },
            _ => {
                self.working_set.error(ParseError::InvalidSequence(
                    format!("Unknown source `({} …)`", head.text),
                    head.span,
                    "not a source form".into(),
                    Some(
                        "a parenthesized source is `(command …)`, `(argv-of …)`, `(script …)` or \
                         `(remote …)`"
                            .into(),
                    ),
                ));
                return None;
            }
        };
        Some((completion, tokens))
    }
}

pub(crate) fn lossy(text: &[u8]) -> String {
    String::from_utf8_lossy(text).into_owned()
}

/// Parse the right-hand side of `type Name = <rhs>`: a type, or a list of parameters `( … )`.
pub(crate) fn parse_type_alias_rhs(
    working_set: &mut StateWorkingSet,
    span: Span,
) -> Option<SyntaxShape> {
    let starting_errors = working_set.parse_errors.len();
    let source = working_set.get_span_contents(span).to_vec();
    let mut reader = Reader::new(working_set, &source, span.start);
    reader.skip_trivia();
    if reader.peek().is_none() {
        reader.working_set.error(ParseError::MissingType(span));
        return None;
    }
    let enclosed = |reader: &mut Reader, open: u8| {
        let start = reader.pos;
        let mut body = if open == b'(' {
            reader.parse_parameters()
        } else {
            reader.parse_bracketed()
        };
        body.span = reader.span(start, reader.pos);
        reader.reject_trailing_completer(
            "a sequence",
            "attach `@source` to the typed holes inside it instead",
        );
        Spanned {
            item: SyntaxShape::Sequence(Box::new(body)),
            span: reader.span(start, reader.pos),
        }
    };
    // A list of parameters is the whole of its `type`; a word's shape may join other types.
    let parsed = if reader.peek() == Some(b'(') {
        enclosed(&mut reader, b'(')
    } else {
        reader.parse_union(|reader| match reader.peek() {
            Some(b'[') => enclosed(reader, b'['),
            _ => reader.parse_shape(Place::Alias),
        })
    };
    reader.expect_end(Place::Alias);
    let shape = parsed.item;
    if !resolves_to_sequence(working_set, &shape) {
        return (working_set.parse_errors.len() == starting_errors).then_some(shape);
    }
    // The type is checked as the hole of a declaration that has nothing else.
    let hole = Element {
        kind: ElementKind::Hole(Hole {
            name: None,
            optional: false,
            rest: false,
            shape,
            shape_span: parsed.span,
        }),
        span: parsed.span,
        description: String::new(),
    };
    check_declaration(working_set, std::slice::from_ref(&hole), None);
    match hole.kind {
        ElementKind::Hole(hole) => Some(hole.shape),
        _ => None,
    }
}

fn elements_have_spread(elements: &[Element]) -> bool {
    elements.iter().any(|el| match &el.kind {
        ElementKind::Spread(_) => true,
        ElementKind::Group(g) => g
            .body
            .branches
            .iter()
            .any(|b| elements_have_spread(&b.elements)),
        _ => false,
    })
}

/// Verify deferred type-alias references after all `type` statements of the current block or
/// module have been parsed.
pub(crate) fn check_block_types(working_set: &mut StateWorkingSet) {
    let forward_refs = working_set.take_block_type_checks();
    let mut errors = Vec::new();
    let mut had_forward_spread = false;

    for forward in forward_refs {
        let alias = working_set.get_type_alias(forward.id);
        let name = alias.name.clone();
        if let TypeUse::Spread { words } = forward.used_as {
            had_forward_spread = true;
            match sequence_of_type_alias(working_set, forward.id) {
                None => errors.push(non_sequence_spread_error(&name, forward.use_span)),
                Some(sequence) if sequence.words != words => {
                    errors.push(spread_kind_error(&name, forward.use_span, words))
                }
                Some(_) => {}
            }
        } else if forward.used_as == TypeUse::Part {
            if lists_parameters(working_set, &SyntaxShape::TypeRef(forward.id)) {
                errors.push(parameters_in_word(forward.use_span));
            }
        } else if forward.def_span.contains_span(forward.use_span) {
            if !matches!(alias.shape.strip_completion(), SyntaxShape::Sequence(_)) {
                errors.push(ParseError::TypeAliasSelfReference(name, forward.use_span));
            }
        } else if !resolves_to_sequence(working_set, &SyntaxShape::TypeRef(forward.id)) {
            errors.push(ParseError::TypeAliasUsedBeforeDefinition(
                name,
                forward.use_span,
                forward.def_span,
            ));
        }
    }

    if had_forward_spread {
        let mut memo_ok = HashSet::new();
        for raw_id in working_set.permanent_state.num_type_aliases()..working_set.num_type_aliases()
        {
            errors.extend(collect_type_alias_spread_errors(
                working_set,
                TypeAliasId::new(raw_id),
                &mut memo_ok,
            ));
        }
    }

    report_unique_errors(working_set, errors);

    if had_forward_spread {
        for raw_id in working_set.permanent_state.num_decls()..working_set.num_decls() {
            let decl_id = DeclId::new(raw_id);
            let Some(mut known) = KnownExternal::find(working_set, decl_id)
                .filter(|known| {
                    (known.decl.readings.iter())
                        .any(|reading| elements_have_spread(&reading.elements))
                })
                .cloned()
            else {
                continue;
            };
            for reading in &known.decl.readings {
                check_declaration(working_set, &reading.elements, Some(&known.decl.route));
            }
            known.project(working_set);
            *working_set.get_decl_mut(decl_id) = Box::new(known);
        }
    }
}

/// A constant record of values and what each means (`{always: "…", never: "…"}`), read as the
/// table of `value` and `description` it stands for. A record that answers as a completer does,
/// `{completions: …, options: {case_sensitive: false}}`, keeps its options, with its completions
/// read so. Any other value is itself.
fn record_as_table(value: Value) -> Value {
    let span = value.span();
    let Value::Record { val, .. } = value else {
        return value;
    };
    // A completer's answer holds its values under `completions`; a record whose `completions`
    // describes a value, `{completions: "Shell completions"}`, is one of values.
    if matches!(
        val.get("completions"),
        Some(Value::List { .. } | Value::Record { .. })
    ) {
        let mut envelope = val.into_owned();
        if let Some(completions) = envelope.get_mut("completions") {
            *completions = record_as_table(std::mem::take(completions));
        }
        return Value::record(envelope, span);
    }
    let rows = val
        .into_owned()
        .into_iter()
        .map(|(key, description)| {
            let mut row = nu_protocol::Record::new();
            row.push("value", Value::string(key, span));
            row.push("description", description);
            Value::record(row, span)
        })
        .collect();
    Value::list(rows, span)
}

/// Whether the command `decl_id` is a provider: it says when its rows go stale (`@refresh`), or
/// answers with a table.
fn is_provider(working_set: &StateWorkingSet, decl_id: DeclId) -> bool {
    let decl = working_set.get_decl(decl_id);
    decl.refresh_policy().is_some()
        || (decl.signature().input_output_types.iter()).any(|(_, output)| {
            matches!(output, Type::Table(_))
                || matches!(output, Type::List(item) if matches!(**item, Type::Record(_)))
        })
}

/// The table `@name` names in `working_set`: a `$const` table, a provider, or a builtin table.
pub fn table_named(working_set: &StateWorkingSet, name: &str) -> Option<TableRef> {
    if name.starts_with('$') {
        let var_id = working_set.find_variable(name.as_bytes())?;
        let value = working_set.get_constant(var_id).ok()?;
        return Some(TableRef::Const(Box::new(record_as_table(value.clone()))));
    }
    match working_set.find_decl(name.as_bytes()) {
        Some(decl_id) => Some(TableRef::Provider(decl_id)),
        None => BuiltinTable::from_name(name.as_bytes()).map(TableRef::Builtin),
    }
}

/// Known columns and types of a table source (from provider `-> table<…>` or `const` list).
pub fn table_columns(
    working_set: &StateWorkingSet,
    table: &TableRef,
) -> Option<Vec<(String, Type)>> {
    let columns: Vec<(String, Type)> = match table {
        TableRef::Provider(decl_id) => working_set
            .get_decl(*decl_id)
            .signature()
            .input_output_types
            .iter()
            .flat_map(|(_, output)| match output {
                Type::Table(cols) => cols.iter().cloned().collect::<Vec<_>>(),
                Type::List(item) => match &**item {
                    Type::Record(cols) => cols.iter().cloned().collect(),
                    _ => vec![],
                },
                _ => vec![],
            })
            .collect(),
        TableRef::Const(value) => match nu_completion::offered(value) {
            Value::List { vals, .. } => {
                let mut cols: Vec<(String, Type)> = vec![];
                for val in vals {
                    if let Value::Record { val: record, .. } = val {
                        for (col, v) in record.iter() {
                            if !cols.iter().any(|(n, _)| n == col) {
                                cols.push((col.clone(), v.get_type()));
                            }
                        }
                    }
                }
                cols
            }
            _ => vec![],
        },
        TableRef::Builtin(_) => vec![],
    };
    (!columns.is_empty()).then_some(columns)
}

pub(crate) fn source_name(working_set: &StateWorkingSet, source: &TableSource) -> String {
    String::from_utf8_lossy(working_set.get_span_contents(source.table_span)).into_owned()
}

pub(crate) fn check_columns(working_set: &mut StateWorkingSet, source: &TableSource) {
    let Some(columns) = table_columns(working_set, &source.table) else {
        return;
    };
    let available: String = columns
        .iter()
        .map(|(n, _)| n.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let errors: Vec<_> = source
        .column
        .iter()
        .chain(source.fixed.iter().map(|f| &f.column))
        .filter(|col| !columns.iter().any(|(n, _)| *n == col.item))
        .map(|col| ParseError::UnknownSourceColumn {
            source_name: source_name(working_set, source),
            column: col.item.clone(),
            columns: available.clone(),
            span: col.span,
        })
        .collect();
    for error in errors {
        working_set.error(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::tests::test_engine;
    use nu_protocol::{FlagValue, Signature};

    /// Extra characters after a type's closing `>` are reported from just after it, however its
    /// brackets nest, are quoted, or are commented out (#19890).
    #[test]
    fn extra_characters_after_a_type_are_the_rest_of_it() {
        let engine = nu_protocol::engine::EngineState::new();
        for ty in [
            "list<int>extra",
            "list<list<int>>extra",
            "record<\"<\": int>extra",
            "record<\">\": int>extra",
            "record<a: int # <\n>extra",
        ] {
            let mut ws = StateWorkingSet::new(&engine);
            let file = ws.add_file("type", ty.as_bytes());
            let span = ws.get_span_for_file(file);
            parse_type(&mut ws, span);
            let mut extra = (ws.parse_errors.iter()).map(|e| ws.get_span_contents(e.span()));
            assert!(
                extra.any(|text| text == b"extra"),
                "{ty}: {:?}",
                ws.parse_errors
            );
        }
    }

    /// What `src`, one statement, declares as read by `read`, and the errors it has.
    fn declared<T>(src: &str, read: impl Fn(&StateWorkingSet) -> T) -> (T, Vec<ParseError>) {
        let engine = test_engine();
        let mut ws = StateWorkingSet::new(&engine);
        crate::parse(&mut ws, None, src.as_bytes(), false);
        (read(&ws), std::mem::take(&mut ws.parse_errors))
    }

    fn signature(ws: &StateWorkingSet) -> Signature {
        let id = ws.find_decl(b"f").expect("`f` is declared");
        ws.get_decl(id).signature()
    }

    fn alias(ws: &StateWorkingSet) -> SyntaxShape {
        let id = ws.find_type_alias(b"t").expect("`t` is a type");
        ws.get_type_alias(id).shape.clone()
    }

    fn extern_hole(ws: &StateWorkingSet) -> SyntaxShape {
        let id = ws.find_decl(b"f").expect("`f` is declared");
        match &ws.get_decl(id).as_extern().expect("an extern").readings[0].elements[0].kind {
            ElementKind::Hole(hole) => hole.shape.clone(),
            ElementKind::Flag(flag) => match &flag.value {
                FlagValue::Value(shape) => shape.item.clone(),
                other => panic!("not a value: {other:?}"),
            },
            other => panic!("not a hole: {other:?}"),
        }
    }

    /// The names, keys and strings of a type are the same ones wherever it is written, and what is
    /// an error in one place is an error in all.
    #[test]
    fn a_type_is_read_alike_wherever_it_is_written() {
        type Read = fn(&StateWorkingSet) -> Type;
        let places: [(&str, Read); 6] = [
            ("def f [x: TYPE] {}", |ws| {
                signature(ws).required_positional[0].shape.to_type()
            }),
            ("def f []: TYPE -> any {}", |ws| {
                signature(ws).input_output_types[0].0.clone()
            }),
            ("let x: TYPE = $in", |ws| {
                let id = ws.find_variable(b"$x").expect("`x` is bound");
                ws.get_variable(id).ty.clone()
            }),
            ("type t = TYPE", |ws| alias(ws).to_type()),
            ("extern f [x: TYPE]", |ws| extern_hole(ws).to_type()),
            ("extern f [--x: TYPE]", |ws| extern_hole(ws).to_type()),
        ];
        let types = [
            ("int", Some("int")),
            ("cell-path", Some("cell-path")),
            ("list", Some("list<any>")),
            ("list<>", Some("list<any>")),
            ("list< int >", Some("list<int>")),
            (
                "record<a: int b: string>",
                Some("record<a: int, b: string>"),
            ),
            ("record<a: int, b>", Some("record<a: int, b: any>")),
            (
                "record<@timestamp: string>",
                Some("record<@timestamp: string>"),
            ),
            (
                "table<a.b: string, @ts: int>",
                Some("table<a.b: string, @ts: int>"),
            ),
            ("record<r#'a b'#: int>", Some("record<a b: int>")),
            (r#"record<"a\tb": int>"#, Some("record<a\tb: int>")),
            (
                "record<'a>b': int, `c]d`: int>",
                Some("record<a>b: int, c]d: int>"),
            ),
            (
                "list<record<é: oneof<int, string>>>",
                Some("list<record<é: oneof<int, string>>>"),
            ),
            ("nope", None),
            ("list<nope>", None),
            ("list<int, int>", None),
            ("record<a: >", None),
            ("record<$a: int>", None),
            ("int<int>", None),
        ];
        for (ty, expected) in types {
            for (place, read) in places {
                let src = place.replace("TYPE", ty);
                let (read, errors) = declared(&src, read);
                match expected {
                    Some(expected) => {
                        assert!(errors.is_empty(), "{src}: {errors:?}");
                        assert_eq!(read.to_string(), expected, "{src}");
                    }
                    None => assert!(!errors.is_empty(), "{src} is read as {read}"),
                }
            }
        }
    }

    /// The words of a list are the same ones after the parameter of a `def`, in a `type` and in an
    /// `extern`.
    #[test]
    fn a_word_list_is_read_alike_wherever_it_is_written() {
        let words = r##"[a, r#'b c'# "d\te" 'f g' `h` @i j.k # a comment
            -l]"##;
        let expected = ["a", "b c", "d\te", "f g", "h", "@i", "j.k", "-l"];
        type Read = fn(&StateWorkingSet) -> Option<Completion>;
        let places: [(&str, Read); 3] = [
            ("def f [x: string@WORDS] {}", |ws| {
                signature(ws).required_positional[0].completion.clone()
            }),
            ("type t = string@WORDS", |ws| {
                shape_completion(ws, &alias(ws))
            }),
            ("extern f [x: string@WORDS]", |ws| {
                shape_completion(ws, &extern_hole(ws))
            }),
        ];
        for (place, read) in places {
            let (completion, errors) = declared(&place.replace("WORDS", words), read);
            assert!(errors.is_empty(), "{place}: {errors:?}");
            match completion {
                Some(Completion::List(NuCow::Owned(read))) => assert_eq!(read, expected, "{place}"),
                other => panic!("{place}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_short_flag_is_any_letter() {
        for place in [
            "def f [--long (-é)] {}",
            "def f [--long(-é)] {}",
            "extern f [--long (-é)]",
        ] {
            let (signature, errors) = declared(place, signature);
            assert!(errors.is_empty(), "{place}: {errors:?}");
            let flag = signature.get_long_flag("long").expect("`--long`");
            assert_eq!(flag.short, Some('é'), "{place}");
        }
    }
}
