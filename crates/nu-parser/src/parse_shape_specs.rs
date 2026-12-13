#![allow(clippy::byte_char_slices)]

//! Parsing of type specifications (`SyntaxShape`) and completion `@source`s, shared across `def`,
//! `type`, `let`/`mut`/`const`, and `extern`.

use std::{any::Any, borrow::Cow, collections::HashSet, sync::Arc};

use crate::{
    TokenContents,
    known_external::{KnownExternal, project_extern_signature},
    lex::lex_signature,
    parse_sequence::{
        check_declaration, collect_type_alias_spread_errors, ends_word, is_name_byte, is_separator,
        lists_parameters, non_sequence_spread_error, parameters_in_word, report_unique_errors,
        sequence_of_type_alias, spread_kind_error,
    },
    parser::parse_value,
};
use nu_protocol::{
    AttachedCompletion, BuiltinTable, CollectionColumns, Completion, DeclId, Delegation, Element,
    ElementKind, FixedColumn, Hole, IntoSpanned, ParseError, Sequence, SequenceBuiltin, ShellError,
    SourceToken, Span, Spanned, SyntaxShape, TableRef, TableSource, Type, TypeAliasId, Value,
    engine::{Command, StateWorkingSet, TypeUse},
    eval_const::eval_constant,
};
use nu_utils::NuCow;

/// The words [`parse_shape_name`] reads as built-in types, which a type alias can't be named.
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

/// [`parse_shape_name`] then convert to [`Type`].
pub fn parse_type(working_set: &mut StateWorkingSet, bytes: &[u8], span: Span) -> Type {
    parse_shape_name(working_set, bytes, span).to_type()
}

/// Map a built-in non-generic type name to its [`SyntaxShape`], reporting the `block` error.
fn builtin_primitive_shape(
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
        b"closure" => SyntaxShape::Closure(None),
        b"datetime" => SyntaxShape::DateTime,
        b"directory" => SyntaxShape::Directory,
        b"duration" => SyntaxShape::Duration,
        b"error" => SyntaxShape::Error,
        b"external_arg" => SyntaxShape::ExternalArgument,
        b"float" => SyntaxShape::Float,
        b"filesize" => SyntaxShape::Filesize,
        b"glob" => SyntaxShape::GlobPattern,
        b"int" => SyntaxShape::Int,
        b"nothing" => SyntaxShape::Nothing,
        b"number" => SyntaxShape::Number,
        b"path" => SyntaxShape::Filepath,
        b"range" => SyntaxShape::Range,
        b"string" => SyntaxShape::String,
        _ => return None,
    })
}

/// Parse the literals of [`Type`]-like [`SyntaxShape`]s including inner types.
///
/// A word that isn't a built-in type is looked up as a type alias and normalized for Nushell
/// value/signature positions (resolving `TypeRef`, unwrapping `WithCompletion`, and erasing
/// completion-language sequences to `string`). A new built-in type word also goes in
/// [`BUILTIN_TYPE_NAMES`], so that no alias can take the name.
///
/// NOTE: Does not provide a mapping to every [`SyntaxShape`].
pub fn parse_shape_name(
    working_set: &mut StateWorkingSet,
    bytes: &[u8],
    span: Span,
) -> SyntaxShape {
    if let Some(shape) = builtin_primitive_shape(working_set, bytes, span) {
        return shape;
    }

    if completer_position(bytes).is_some() {
        working_set.error(ParseError::LabeledErrorWithHelp {
            error: "Unexpected custom completer in type spec".into(),
            label: "Type specifications do not support custom completers".into(),
            help: "A custom completer goes after the whole parameter type, as in \
                   `bar: oneof<string>@baz`"
                .into(),
            span,
        });
        working_set.error(ParseError::UnknownType(span));
        return SyntaxShape::Any;
    }
    if matches!(type_name(bytes), b"oneof" | b"list" | b"record" | b"table") {
        return parse_generic_shape(working_set, bytes, span);
    }

    expand_type_alias(working_set, bytes, span)
}

/// Returns where the custom completer starts in a parameter's type, as in `string@completer`.
///
/// An `@` inside the type parameters of a generic type (`oneof<string@completer>`), or in quotes
/// or a comment, doesn't count, so that the whole type is parsed and a misplaced completer is
/// reported there.
pub(crate) fn completer_position(contents: &[u8]) -> Option<usize> {
    if !contents.contains(&b'@') {
        return None;
    }
    let (tokens, _) = lex_signature(contents, 0, &[], &[b'@'], false);
    tokens
        .iter()
        .find(|token| contents[token.span.start..token.span.end] == *b"@")
        .map(|token| token.span.start)
}

/// The part of a type before its type parameters: `list` for `list<int>`.
fn type_name(bytes: &[u8]) -> &[u8] {
    bytes
        .iter()
        .position(|b| *b == b'<')
        .map_or(bytes, |idx| &bytes[..idx])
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
        SyntaxShape::Sequence(_) | SyntaxShape::SequenceBuiltin(_) => SyntaxShape::String,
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

/// The completion a parameter annotated with the type alias `bytes` gets when it writes none
/// of its own: the alias's `@source` (`type color = string@[red green]`).
pub(crate) fn type_alias_completion(
    working_set: &StateWorkingSet,
    bytes: &[u8],
) -> Option<Completion> {
    let id = working_set.find_type_alias(bytes)?;
    shape_completion(working_set, &working_set.get_type_alias(id).shape)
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

/// Return what the type alias `bytes` expands to in a Nushell value/signature position, or report
/// why `bytes` names no type.
fn expand_type_alias(working_set: &mut StateWorkingSet, bytes: &[u8], span: Span) -> SyntaxShape {
    let name = type_name(bytes);

    if let Some(type_alias_id) = working_set.find_type_alias(name) {
        if name.len() < bytes.len() {
            working_set.error(ParseError::TypeAliasWithParams(
                String::from_utf8_lossy(name).into_owned(),
                Span::new(span.start + name.len(), span.end),
            ));
        }
        let shape = working_set.get_type_alias(type_alias_id).shape.clone();
        return resolve_for_signature(working_set, &shape);
    }

    // Plugin-defined custom value types, such as `polars_dataframe`, take no type parameters.
    if name.len() == bytes.len() && working_set.find_custom_type(name) {
        return SyntaxShape::Custom(String::from_utf8_lossy(name).into());
    }

    // A `type` statement for this name further on, recorded with the predeclarations, makes this
    // a use before the definition, or a use inside it.
    let definition = working_set
        .find_type_predecls(name)
        .find(|(_, definition)| definition.end > span.start)
        .map(|(_, definition)| definition);
    let error = match definition {
        Some(definition) if definition.contains_span(span) => {
            ParseError::TypeAliasSelfReference(String::from_utf8_lossy(name).into_owned(), span)
        }
        Some(definition) => ParseError::TypeAliasUsedBeforeDefinition(
            String::from_utf8_lossy(name).into_owned(),
            span,
            definition,
        ),
        None => ParseError::UnknownType(span),
    };
    working_set.error(error);

    SyntaxShape::Any
}

/// Handles the specification of custom completions with `type@completer`.
///
/// Plain word lists (`@[true false null]`, no `{`, `(`, `$`) offer their words as written;
/// lists with records/variables/expressions and command names evaluate as Nushell constants.
pub fn parse_completer(
    working_set: &mut StateWorkingSet,
    bytes: &[u8],
    span: Span,
) -> Option<Completion> {
    if is_plain_word_list_bytes(bytes) {
        let mut reader = Reader::new(working_set, span);
        return Some(Completion::List(NuCow::Owned(reader.read_word_list())));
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
                    Value::Record { val, .. } => val
                        .get("value")
                        .ok_or(ShellError::CantFindColumn {
                            col_name: "value".into(),
                            span: None,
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
            .find_decl(val.as_bytes())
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

/// Whether `bytes` is a bracketed plain word list (`@[true false null]`) with no Nushell
/// expressions (`{`, `(`, `$`).
fn is_plain_word_list_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(b"[")
        && bytes.ends_with(b"]")
        && !bytes.iter().any(|b| matches!(b, b'{' | b'(' | b'$'))
}

fn parse_generic_shape(
    working_set: &mut StateWorkingSet<'_>,
    bytes: &[u8],
    span: Span,
) -> SyntaxShape {
    let (type_name, type_params) = split_generic_params(working_set, bytes, span);
    match type_name {
        b"oneof" => SyntaxShape::OneOf(match type_params {
            Some(params) => parse_type_params(working_set, params),
            None => vec![],
        }),
        b"list" => SyntaxShape::List(Box::new(match type_params {
            Some(params) => {
                let mut parsed_params = parse_type_params(working_set, params);
                if parsed_params.len() > 1 {
                    working_set.error(ParseError::LabeledError(
                        "expected a single type parameter".into(),
                        "only one parameter allowed".into(),
                        params.span,
                    ));
                    SyntaxShape::Any
                } else {
                    parsed_params.pop().unwrap_or(SyntaxShape::Any)
                }
            }
            None => SyntaxShape::Any,
        })),
        b"record" => SyntaxShape::Record(
            type_params
                .map(|params| parse_named_type_params(working_set, params))
                .unwrap_or_default(),
        ),
        b"table" => SyntaxShape::Table(
            type_params
                .map(|params| parse_named_type_params(working_set, params))
                .unwrap_or_default(),
        ),
        _ => {
            working_set.error(ParseError::UnknownType(span));
            SyntaxShape::Any
        }
    }
}

fn split_generic_params<'a>(
    working_set: &mut StateWorkingSet,
    bytes: &'a [u8],
    span: Span,
) -> (&'a [u8], Option<Spanned<&'a [u8]>>) {
    let Some(open_delim_pos) = bytes.iter().position(|&c| c == b'<') else {
        return (bytes, None);
    };

    let type_name = &bytes[..open_delim_pos];
    let params = &bytes[(open_delim_pos + 1)..];
    let start = span.start + type_name.len() + 1;

    if params.ends_with(b">") {
        let end = span.end - 1;
        (
            type_name,
            Some((&params[..(params.len() - 1)]).into_spanned(Span::new(start, end))),
        )
    } else if let Some(close_delim_pos) = params.iter().position(|it| *it == b'>') {
        let span = Span::new(start + close_delim_pos, span.end);

        working_set.error(ParseError::LabeledError(
            "Extra characters in the parameter name".into(),
            "extra characters".into(),
            span,
        ));

        (bytes, None)
    } else {
        let open = ParseError::opener_span(span, 1);
        working_set.error(ParseError::unclosed(">", open, span));
        (bytes, None)
    }
}

fn parse_named_type_params(
    working_set: &mut StateWorkingSet,
    Spanned { item: source, span }: Spanned<&[u8]>,
) -> CollectionColumns<SyntaxShape> {
    let (tokens, err) = lex_signature(source, span.start, &[b'\n', b'\r'], &[b':', b','], true);

    if let Some(err) = err {
        working_set.error(err);
        return CollectionColumns::default();
    }

    let mut sig = Vec::new();
    let mut idx = 0;

    let key_error = |span| {
        ParseError::LabeledError(
            "annotation key not string".into(),
            "must be a string".into(),
            span,
        )
    };

    while idx < tokens.len() {
        let TokenContents::Item = tokens[idx].contents else {
            working_set.error(key_error(tokens[idx].span));
            return CollectionColumns::default();
        };

        if working_set
            .get_span_contents(tokens[idx].span)
            .starts_with(b",")
        {
            idx += 1;
            continue;
        }

        let Some(key) =
            parse_value(working_set, tokens[idx].span, &SyntaxShape::String, None).as_string()
        else {
            working_set.error(key_error(tokens[idx].span));
            return CollectionColumns::default();
        };

        // Allow `record<name>` where the user leaves out the type.
        if idx + 1 == tokens.len() {
            sig.push((key, SyntaxShape::Any));
            break;
        } else {
            idx += 1;
        }

        let maybe_colon = working_set.get_span_contents(tokens[idx].span);
        match maybe_colon {
            b":" => {
                if idx + 1 == tokens.len() {
                    working_set.error(ParseError::Expected("type after colon", tokens[idx].span));
                    break;
                } else {
                    idx += 1;
                }
            }
            b"," => {
                idx += 1;
                sig.push((key, SyntaxShape::Any));
                continue;
            }
            _ => {
                sig.push((key, SyntaxShape::Any));
                continue;
            }
        }

        let shape_bytes = working_set.get_span_contents(tokens[idx].span).to_vec();
        let shape = parse_shape_name(working_set, &shape_bytes, tokens[idx].span);
        sig.push((key, shape));
        idx += 1;
    }

    sig.into()
}

fn parse_type_params(
    working_set: &mut StateWorkingSet,
    Spanned { item: source, span }: Spanned<&[u8]>,
) -> Vec<SyntaxShape> {
    let (tokens, err) = lex_signature(source, span.start, &[b'\n', b'\r'], &[b':', b','], true);

    if let Some(err) = err {
        working_set.error(err);
        return Vec::new();
    }

    let mut sig = vec![];
    let mut idx = 0;

    while idx < tokens.len() {
        if working_set
            .get_span_contents(tokens[idx].span)
            .starts_with(b",")
        {
            idx += 1;
            continue;
        }

        let shape_bytes = working_set.get_span_contents(tokens[idx].span).to_vec();
        let shape = parse_shape_name(working_set, &shape_bytes, tokens[idx].span);
        sig.push(shape);
        idx += 1;
    }

    sig
}
// --- Unified byte reader for types, `@source`s, sequences, and extern signatures ---

/// Reads types, `@source`s, sequences, and extern bodies byte by byte from one source span.
pub(crate) struct Reader<'a, 'b> {
    pub(crate) working_set: &'a mut StateWorkingSet<'b>,
    pub(crate) span: Span,
    pub(crate) base: usize,
    pub(crate) pos: usize,
}

type SourceTokens = Vec<(Span, SourceToken)>;

struct SourceWord {
    text: String,
    span: Span,
    is_flag: bool,
    list: Option<(Vec<String>, SourceTokens)>,
}

impl<'a, 'b> Reader<'a, 'b> {
    pub(crate) fn new(working_set: &'a mut StateWorkingSet<'b>, span: Span) -> Self {
        let len = working_set.get_span_contents(span).len();
        let span = Span::new(span.start, span.start + len);
        Self {
            working_set,
            span,
            base: span.start,
            pos: 0,
        }
    }
    #[inline]
    pub(crate) fn src(&self) -> &[u8] {
        self.working_set.get_span_contents(self.span)
    }

    pub(crate) fn peek(&self) -> Option<u8> {
        self.src().get(self.pos).copied()
    }

    pub(crate) fn peek_at(&self, at: usize) -> Option<u8> {
        self.src().get(at).copied()
    }

    pub(crate) fn rest(&self) -> &[u8] {
        let src = self.src();
        &src[self.pos.min(src.len())..]
    }

    pub(crate) fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.base + start, self.base + end)
    }

    pub(crate) fn text(&self, start: usize, end: usize) -> String {
        let src = self.src();
        let end = end.min(src.len());
        String::from_utf8_lossy(&src[start.min(end)..end]).into_owned()
    }

    pub(crate) fn spanned(&self, start: usize, end: usize) -> Spanned<String> {
        Spanned {
            item: self.text(start, end),
            span: self.span(start, end),
        }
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
    pub(crate) fn skip_trivia(&mut self) -> Vec<(String, bool)> {
        let (mut comments, mut newlines) = (vec![], 0);
        loop {
            match self.peek() {
                Some(b) if is_separator(b) => {
                    newlines += usize::from(b == b'\n');
                    self.pos += 1;
                }
                Some(b'#') => {
                    let start = self.pos;
                    let standalone = self.src()[..start]
                        .rsplit(|b| *b == b'\n')
                        .next()
                        .is_some_and(|line| line.iter().all(u8::is_ascii_whitespace));
                    while self.peek().is_some_and(|b| b != b'\n') {
                        self.pos += 1;
                    }
                    if newlines < 2 {
                        comments.push((
                            self.text(start + 1, self.pos).trim().to_string(),
                            standalone,
                        ));
                        newlines = 0;
                    }
                }
                _ => return comments,
            }
        }
    }

    pub(crate) fn read_name(&mut self) -> (usize, usize) {
        let start = self.pos;
        while self.peek().is_some_and(is_name_byte) {
            self.pos += 1;
        }
        (start, self.pos)
    }

    /// Advance `self.pos` by one UTF-8 character (or to the next character boundary on invalid
    /// bytes), guaranteeing progress without landing mid-codepoint.
    pub(crate) fn advance_char(&mut self) {
        let rest = self.rest();
        if rest.is_empty() {
            return;
        }
        let step = match std::str::from_utf8(rest) {
            Ok(s) => s.chars().next().map_or(1, char::len_utf8),
            Err(err) if err.valid_up_to() > 0 => std::str::from_utf8(&rest[..err.valid_up_to()])
                .ok()
                .and_then(|s| s.chars().next())
                .map_or(1, char::len_utf8),
            Err(err) => {
                let mut step = err.error_len().unwrap_or(rest.len()).max(1);
                while step < rest.len() && (rest[step] & 0b1100_0000) == 0b1000_0000 {
                    step += 1;
                }
                step
            }
        };
        self.pos = (self.pos + step).min(self.src().len());
    }

    /// The index just past the quote that closes the one at `open`.
    pub(crate) fn quote_end(&self, open: usize) -> Option<usize> {
        let src = self.src();
        let quote = *src.get(open)?;
        let mut at = open + 1;
        while at < src.len() {
            match src[at] {
                b'\\' if quote == b'"' => at += 2,
                b if b == quote => return Some(at + 1),
                _ => at += 1,
            }
        }
        None
    }

    /// The index just past the bracket that closes `open`, skipping quotes and `#` comments.
    pub(crate) fn closing(&self, open: usize) -> Option<usize> {
        let src = self.src();
        let (opener, closer) = match *src.get(open)? {
            b'(' => (b'(', b')'),
            b'[' => (b'[', b']'),
            b'<' => (b'<', b'>'),
            b'{' => (b'{', b'}'),
            _ => return None,
        };
        let (mut depth, mut at) = (0usize, open);
        while at < src.len() {
            match src[at] {
                b'"' | b'\'' | b'`' => {
                    at = self.quote_end(at)?;
                    continue;
                }
                b'#' if at == open
                    || src[at - 1].is_ascii_whitespace()
                    || matches!(src[at - 1], b',' | b'(' | b'[' | b'{' | b'|') =>
                {
                    while at < src.len() && src[at] != b'\n' {
                        at += 1;
                    }
                    continue;
                }
                b if b == opener => depth += 1,
                b if b == closer => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(at + 1);
                    }
                }
                _ => {}
            }
            at += 1;
        }
        None
    }
    pub(crate) fn skip_completer_token(&mut self) {
        if self.peek() == Some(b'@') {
            self.pos += 1;
            self.skip_word();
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
        let (end, closer) = match self.src().get(open) {
            Some(b'"') => (self.quote_end(open), "\""),
            Some(b'\'') => (self.quote_end(open), "'"),
            Some(b'`') => (self.quote_end(open), "`"),
            Some(b'(') => (self.closing(open), ")"),
            Some(b'[') => (self.closing(open), "]"),
            Some(b'{') => (self.closing(open), "}"),
            Some(b'<') => (self.closing(open), ">"),
            _ => return open + 1,
        };
        end.unwrap_or_else(|| {
            let len = self.src().len();
            let (open_span, end) = (self.span(open, open + 1), self.span(len, len));
            self.working_set
                .error(ParseError::unclosed(closer, open_span, end));
            len
        })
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
    /// Read the quoted string at the current position, returning `(text, content_start, content_end)`.
    pub(crate) fn read_quoted(&mut self) -> Option<(String, usize, usize)> {
        let open = self.pos;
        let Some(end) = self.quote_end(open) else {
            let len = self.src().len();
            let quote = char::from(*self.src().get(open)?).to_string();
            let (open_span, end_span) = (self.span(open, open + 1), self.span(len, len));
            self.working_set
                .error(ParseError::unclosed(quote, open_span, end_span));
            self.pos = len;
            return None;
        };
        let src = self.src();
        let contents = &src[open + 1..end - 1];
        let text = if src[open] == b'"' {
            unescape_double_quoted(contents)
        } else {
            String::from_utf8_lossy(contents).into_owned()
        };
        self.pos = end;
        Some((text, open + 1, end - 1))
    }

    /// Read `[ … ]` as plain words (unquoting quoted items) alongside highlighting token spans.
    pub(crate) fn read_word_list_spanned(&mut self) -> (Vec<String>, SourceTokens) {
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
            if matches!(self.peek(), Some(b'"' | b'\'' | b'`')) {
                let Some((text, _, _)) = self.read_quoted() else {
                    break;
                };
                tokens.push((self.span(start, self.pos), SourceToken::String));
                items.push(text);
            } else {
                while self.pos < inner_end && !self.peek().is_some_and(is_separator) {
                    self.pos += 1;
                }
                tokens.push((self.span(start, self.pos), SourceToken::String));
                items.push(self.text(start, self.pos));
            }
        }
        if inner_end < end {
            tokens.push((self.span(inner_end, end), SourceToken::List));
        }
        self.pos = end;
        (items, tokens)
    }

    pub(crate) fn read_word_list(&mut self) -> Vec<String> {
        self.read_word_list_spanned().0
    }

    /// A type, with the types a `|` joins to it: `string@$FORMATS | string` offers the constant's
    /// values and takes any other word. Wherever a type is written, a `|` and another type go on
    /// with it; between parameters, or the parts of a sequence, a `|` separates alternatives.
    pub(crate) fn parse_type(&mut self, in_sequence: bool) -> Spanned<SyntaxShape> {
        self.parse_union(|reader| reader.parse_shape(in_sequence))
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
        match self.peek() {
            Some(b'[') => true,
            Some(byte) if is_name_byte(byte) => {
                let len = self.rest().iter().take_while(|b| is_name_byte(**b)).count();
                let name = self.rest()[..len].to_vec();
                !matches!(self.peek_at(self.pos + len), Some(b':' | b'?'))
                    && (BUILTIN_TYPE_NAMES.contains(&name.as_slice())
                        || SequenceBuiltin::from_name(&name).is_some()
                        || self.working_set.find_type_alias(&name).is_some()
                        || self.working_set.find_type_predecls(&name).next().is_some()
                        || self.working_set.find_custom_type(&name))
            }
            _ => false,
        }
    }

    /// Parse a type shape and any trailing `@source`.
    pub(crate) fn parse_shape(&mut self, in_sequence: bool) -> Spanned<SyntaxShape> {
        let start = self.pos;
        let mut shape = match self.peek() {
            Some(b'[') => SyntaxShape::Sequence(Box::new(self.parse_bracketed())),
            Some(b) if is_name_byte(b) => {
                let (ns, ne) = self.read_name();
                if self.peek() == Some(b'<') {
                    self.parse_generic(ns, ne, in_sequence)
                } else {
                    self.resolve_shape_name(ns, ne, in_sequence)
                }
            }
            _ => {
                let span = self.span(self.pos, self.pos);
                self.working_set.error(ParseError::Expected("type", span));
                SyntaxShape::Any
            }
        };
        let shape_span = self.span(start, self.pos);
        if self.peek() == Some(b'@') && matches!(shape, SyntaxShape::OneOf(_)) {
            let at = self.pos;
            self.skip_completer_token();
            self.invalid(
                "A source after a whole union",
                "a source goes on the type whose values it lists",
                at,
                self.pos,
                "write it on that type, `int | string@[auto max]`; `string@[auto max] | string` \
                 also takes any other word",
            );
        } else if self.peek() == Some(b'@') {
            let at = self.pos;
            if let Some((item, tokens)) = self.parse_source() {
                let attached = AttachedCompletion {
                    item,
                    span: self.span(at, self.pos),
                    tokens,
                };
                shape = SyntaxShape::WithCompletion(Box::new(shape), Box::new(attached));
            }
        }
        Spanned {
            item: shape,
            span: shape_span,
        }
    }

    fn resolve_shape_name(&mut self, start: usize, end: usize, in_sequence: bool) -> SyntaxShape {
        let name = self.src()[start..end].to_vec();
        let span = self.span(start, end);
        if let Some(builtin) = SequenceBuiltin::from_name(&name) {
            return SyntaxShape::SequenceBuiltin(builtin);
        }
        if let Some(shape) = builtin_primitive_shape(self.working_set, &name, span) {
            return shape;
        }
        match name.as_slice() {
            b"list" => return SyntaxShape::List(Box::new(SyntaxShape::Any)),
            b"record" => return SyntaxShape::Record(CollectionColumns::default()),
            b"table" => return SyntaxShape::Table(CollectionColumns::default()),
            b"oneof" => return SyntaxShape::OneOf(vec![]),
            _ => {}
        }
        if let Some(id) = self.working_set.find_type_alias(&name) {
            if crate::parse_sequence::type_spread_only(self.working_set, id) {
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
            let shape = &self.working_set.get_type_alias(id).shape;
            return if in_sequence || shape.has_completion_syntax() {
                SyntaxShape::TypeRef(id)
            } else {
                shape.clone()
            };
        }
        if self.working_set.find_custom_type(&name) {
            return SyntaxShape::Custom(String::from_utf8_lossy(&name).into());
        }
        let predecl = self
            .working_set
            .find_type_predecls(&name)
            .find(|(_, def_span)| def_span.end > span.start);
        if let Some((id, def_span)) = predecl {
            if !in_sequence {
                self.working_set
                    .record_forward_type_ref(id, TypeUse::Shape, span, def_span);
            }
            return SyntaxShape::TypeRef(id);
        }
        self.working_set.error(ParseError::UnknownType(span));
        SyntaxShape::Any
    }

    /// `list<T>`, `record<k: T, …>`, `table<k: T, …>`, `oneof<…>`, or an error.
    fn parse_generic(
        &mut self,
        name_start: usize,
        name_end: usize,
        in_sequence: bool,
    ) -> SyntaxShape {
        let open = self.pos;
        let (inner_end, end) = self.bracket_bounds(open);
        let name = self.src()[name_start..name_end].to_vec();
        match name.as_slice() {
            b"list" => {
                self.pos = open + 1;
                self.skip_whitespace();
                if self.pos >= inner_end {
                    self.pos = end;
                    return SyntaxShape::List(Box::new(SyntaxShape::Any));
                }
                let mut inner = self.parse_type(in_sequence).item;
                self.skip_whitespace();
                if self.pos < inner_end {
                    if self.peek() == Some(b',') {
                        let params_span = self.span(open + 1, inner_end);
                        self.working_set.error(ParseError::LabeledError(
                            "expected a single type parameter".into(),
                            "only one parameter allowed".into(),
                            params_span,
                        ));
                        inner = SyntaxShape::Any;
                    } else {
                        let extra = self.span(self.pos, inner_end);
                        self.working_set.error(ParseError::ExtraTokens(extra));
                    }
                }
                self.pos = end;
                SyntaxShape::List(Box::new(inner))
            }
            b"record" | b"table" => {
                let cols = self.parse_columns_generic(open, inner_end, end, in_sequence);
                if name.as_slice() == b"record" {
                    SyntaxShape::Record(cols)
                } else {
                    SyntaxShape::Table(cols)
                }
            }
            b"oneof" => {
                self.pos = open + 1;
                let mut items = vec![];
                loop {
                    self.skip_trivia();
                    if self.pos >= inner_end {
                        break;
                    }
                    let before = self.pos;
                    items.push(self.parse_type(in_sequence).item);
                    if self.pos == before {
                        break;
                    }
                }
                self.pos = end;
                SyntaxShape::OneOf(items)
            }
            _ => {
                self.pos = end;
                let known = self.working_set.find_type_alias(&name).is_some()
                    || self.working_set.find_type_predecls(&name).next().is_some();
                let err = if known {
                    ParseError::TypeAliasWithParams(
                        String::from_utf8_lossy(&name).into_owned(),
                        self.span(open, end),
                    )
                } else {
                    ParseError::UnknownType(self.span(name_start, end))
                };
                self.working_set.error(err);
                SyntaxShape::Any
            }
        }
    }

    fn parse_columns_generic(
        &mut self,
        open: usize,
        inner_end: usize,
        end: usize,
        in_sequence: bool,
    ) -> CollectionColumns<SyntaxShape> {
        self.pos = open + 1;
        let mut fields = vec![];
        loop {
            self.skip_trivia();
            if self.pos >= inner_end {
                break;
            }
            let key = if matches!(self.peek(), Some(b'"' | b'\'' | b'`')) {
                let Some((text, _, _)) = self.read_quoted() else {
                    break;
                };
                text
            } else {
                let (ks, ke) = self.read_name();
                self.text(ks, ke)
            };
            self.skip_spaces();
            if key.is_empty() {
                let span = self.span(self.pos, self.pos);
                self.working_set
                    .error(ParseError::Expected("`key: type` in record<…>", span));
                break;
            }
            if self.peek() != Some(b':') {
                if self.pos >= inner_end || self.peek().is_some_and(is_separator) {
                    fields.push((key, SyntaxShape::Any));
                    continue;
                }
                let span = self.span(self.pos, self.pos);
                self.working_set
                    .error(ParseError::Expected("`key: type` in record<…>", span));
                break;
            }
            let colon = self.pos;
            self.pos += 1;
            self.skip_whitespace();
            if self.pos >= inner_end {
                let span = self.span(colon, colon + 1);
                self.working_set
                    .error(ParseError::Expected("type after colon", span));
                break;
            }
            fields.push((key, self.parse_type(in_sequence).item));
        }
        self.pos = end;
        fields.into()
    }

    // --- `@source` parsing ---

    pub(crate) fn parse_source(&mut self) -> Option<(Completion, SourceTokens)> {
        let at = self.pos;
        self.pos += 1;
        match self.peek() {
            Some(b'[') => {
                if let Some(end) = self.closing(self.pos)
                    && is_plain_word_list_bytes(&self.src()[self.pos..end])
                {
                    let (words, tokens) = self.read_word_list_spanned();
                    return Some((Completion::List(NuCow::Owned(words)), tokens));
                }
                let end = self.end_or_report(self.pos);
                let (bytes, span) = (self.src()[self.pos..end].to_vec(), self.span(self.pos, end));
                self.pos = end;
                parse_completer(self.working_set, &bytes, span).map(|c| (c, vec![]))
            }
            Some(b'"' | b'\'' | b'`') => {
                let start = self.pos;
                self.read_quoted()?;
                let (bytes, span) = (
                    self.src()[start..self.pos].to_vec(),
                    self.span(start, self.pos),
                );
                parse_completer(self.working_set, &bytes, span).map(|c| (c, vec![]))
            }
            Some(b'$') => self.parse_const_source(),
            Some(b'(') => self.parse_delegation(),
            Some(b) if is_name_byte(b) => self.parse_named_source().map(|c| (c, vec![])),
            _ => {
                let span = self.span(at, self.pos);
                self.working_set
                    .error(ParseError::Expected("completion source after `@`", span));
                None
            }
        }
    }

    fn parse_projection(&mut self) -> (Option<Spanned<String>>, Vec<FixedColumn>) {
        let column = if self.peek() == Some(b'.') {
            self.pos += 1;
            let (start, end) = self.read_name();
            if start == end {
                let span = self.span(start, end);
                self.working_set
                    .error(ParseError::Expected("column name after `.`", span));
                None
            } else {
                Some(self.spanned(start, end))
            }
        } else {
            None
        };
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
            let (ks, ke) = self.read_name();
            self.skip_spaces();
            if ks == ke || self.peek() != Some(b':') {
                let span = self.span(self.pos, self.pos);
                self.working_set
                    .error(ParseError::Expected("`column: value`", span));
                break;
            }
            self.pos += 1;
            self.skip_spaces();
            let value = if matches!(self.peek(), Some(b'"' | b'\'' | b'`')) {
                let Some((text, s, e)) = self.read_quoted() else {
                    break;
                };
                Spanned {
                    item: text,
                    span: self.span(s, e),
                }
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
                column: self.spanned(ks, ke),
                value,
            });
        }
        self.pos = end;
        fixed
    }

    fn parse_named_source(&mut self) -> Option<Completion> {
        let (ns, ne) = self.read_name();
        let (name, name_span) = (self.src()[ns..ne].to_vec(), self.span(ns, ne));
        let (column, fixed) = self.parse_projection();
        let plain = column.is_none() && fixed.is_empty();
        if plain {
            match name.as_slice() {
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
        let provider = self.working_set.find_decl(&name).filter(|&id| {
            !self.working_set.get_decl(id).is_known_external()
                || BuiltinTable::from_name(&name).is_none()
        });
        let table = if let Some(decl_id) = provider {
            // A command is asked as a completer is, unless it is a provider, whose rows are kept:
            // one that says when they go stale (`@refresh`) or answers with a table, of which a
            // hole without a column reads the one named like it, or `value`.
            if plain && !is_provider(self.working_set, decl_id) {
                return Some(Completion::Command(decl_id));
            }
            TableRef::Provider(decl_id)
        } else if let Some(builtin) = BuiltinTable::from_name(&name) {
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
        let (_, ne) = self.read_name();
        let (name, name_span) = (self.src()[start..ne].to_vec(), self.span(start, ne));
        let (column, fixed) = self.parse_projection();
        let binding = self.working_set.find_variable(&name).and_then(|var_id| {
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
                ne,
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

    fn read_source_words(&mut self, inner_end: usize, end: usize) -> Vec<SourceWord> {
        let mut words = vec![];
        self.pos += 1;
        loop {
            self.skip_whitespace();
            if self.pos >= inner_end {
                break;
            }
            let start = self.pos;
            let (text, is_flag, list) = match self.peek() {
                Some(b'"' | b'\'' | b'`') => match self.read_quoted() {
                    Some((text, _, _)) => (text, false, None),
                    None => break,
                },
                Some(b'[') => {
                    let (items, tokens) = self.read_word_list_spanned();
                    (self.text(start, self.pos), false, Some((items, tokens)))
                }
                _ => {
                    let starts_dash = self.peek() == Some(b'-');
                    while self.pos < inner_end
                        && !self.peek().is_some_and(|b| b.is_ascii_whitespace())
                    {
                        self.pos += 1;
                    }
                    (self.text(start, self.pos), starts_dash, None)
                }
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
            item: w.text.clone(),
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
        let completion = match head.text.as_str() {
            "command" => {
                let (mut until, mut repeat, mut placeholder) = (vec![], false, None);
                let mut iter = args.iter();
                while let Some(w) = iter.next() {
                    match w.text.as_str() {
                        "--until" => match iter.next() {
                            Some(val) => {
                                until = val.list.as_ref().map_or_else(
                                    || vec![val.text.clone()],
                                    |(items, _)| items.clone(),
                                )
                            }
                            None => unexpected(self, w),
                        },
                        "--placeholder" => match iter.next() {
                            Some(val) => placeholder = Some(val.text.clone()),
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
                    match (w.text.as_str() == "--split").then(|| rest.next()) {
                        Some(Some(by)) => split = Some(by.text.clone()),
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

/// Unescape a double-quoted string literal (`\n`, `\r`, `\t`, `\"`, `\\`).
pub(crate) fn unescape_double_quoted(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(escaped) = chars.next()
        {
            out.push(match escaped {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => other,
            });
        } else {
            out.push(ch);
        }
    }
    out
}

/// Parse the right-hand side of `type Name = <rhs>`: a type, or a list of parameters `( … )`.
pub(crate) fn parse_type_alias_rhs(
    working_set: &mut StateWorkingSet,
    span: Span,
) -> Option<SyntaxShape> {
    let starting_errors = working_set.parse_errors.len();
    let mut reader = Reader::new(working_set, span);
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
            _ => reader.parse_shape(false),
        })
    };
    reader.skip_trivia();
    if reader.peek().is_some() {
        let extra = reader.span(reader.pos, reader.src().len());
        reader.working_set.error(ParseError::ExtraTokens(extra));
    }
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
            let snapshot = {
                let cmd: &dyn Command = working_set.get_decl(decl_id);
                (cmd as &dyn Any)
                    .downcast_ref::<KnownExternal>()
                    .filter(|ke| {
                        ke.decl
                            .readings
                            .iter()
                            .any(|r| elements_have_spread(&r.elements))
                    })
                    .map(|ke| {
                        (
                            Arc::clone(&ke.decl),
                            ke.search_terms.clone(),
                            ke.category.clone(),
                        )
                    })
            };
            let Some((decl, terms, cat)) = snapshot else {
                continue;
            };
            for reading in &decl.readings {
                check_declaration(working_set, &reading.elements, Some(&decl.route));
            }
            let projected = project_extern_signature(working_set, &decl, &terms, cat);
            let cmd_mut: &mut dyn Command = &mut **working_set.get_decl_mut(decl_id);
            if let Some(ke) = (cmd_mut as &mut dyn Any).downcast_mut::<KnownExternal>() {
                ke.projected_signature = projected;
            }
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
        TableRef::Const(value) => match match &**value {
            Value::Record { val, .. } => val.get("completions").unwrap_or(value),
            other => other,
        } {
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
