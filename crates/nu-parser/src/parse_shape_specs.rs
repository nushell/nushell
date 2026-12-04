#![allow(clippy::byte_char_slices)]

//! Parsing of type specifications (`SyntaxShape`) and completion `@source`s, shared across `def`,
//! `type`, `let`/`mut`/`const`, and `extern`.
//!
//! `def` and value annotations use [`parse_shape_name`] / [`parse_type`] / [`parse_completer`],
//! which normalize completion-language shapes (`Sequence`, `TypeRef`, `WithCompletion`) down to
//! ordinary Nushell shapes. `type` and `extern` use [`Reader`] (`parse_type_alias_rhs`,
//! `Reader::parse_shape`, `Reader::parse_source`), which keep sequences, alias references, and
//! `@source`s intact as [`SyntaxShape`] variants.

use std::{borrow::Cow, collections::HashSet};

use crate::{
    TokenContents,
    lex::lex_signature,
    parse_sequence::{check_declaration, ends_word, is_name_byte, is_separator},
    parser::parse_value,
};
use nu_protocol::{
    AttachedCompletion, Branch, BuiltinTable, CollectionColumns, Completion, Delegation, Element,
    ElementKind, FixedColumn, Group, Hole, IntoSpanned, Ledger, LedgerOp, ParseError, Repeat,
    Sequence, SequenceBuiltin, ShellError, SourceToken, Span, Spanned, SyntaxShape, TableRef,
    TableSource, Type, TypeAliasId, Value, engine::StateWorkingSet, eval_const::eval_constant,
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
/// `WithCompletion`, and turns completion-language sequences (`Sequence`, `SequenceBuiltin`,
/// `ExternArgv`) into `SyntaxShape::String`.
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
    match shape {
        SyntaxShape::TypeRef(id) => {
            if !seen.insert(*id) {
                return SyntaxShape::String;
            }
            let resolved =
                resolve_shape_inner(working_set, &working_set.get_type_alias(*id).shape, seen);
            seen.remove(id);
            resolved
        }
        SyntaxShape::WithCompletion(inner, _) => resolve_shape_inner(working_set, inner, seen),
        SyntaxShape::Sequence(_) | SyntaxShape::SequenceBuiltin(_) | SyntaxShape::ExternArgv(_) => {
            SyntaxShape::String
        }
        SyntaxShape::List(inner) => {
            SyntaxShape::List(Box::new(resolve_shape_inner(working_set, inner, seen)))
        }
        SyntaxShape::Record(columns) => SyntaxShape::Record(
            columns
                .iter()
                .map(|(k, s)| (k.clone(), resolve_shape_inner(working_set, s, seen)))
                .collect(),
        ),
        SyntaxShape::Table(columns) => SyntaxShape::Table(
            columns
                .iter()
                .map(|(k, s)| (k.clone(), resolve_shape_inner(working_set, s, seen)))
                .collect(),
        ),
        SyntaxShape::OneOf(shapes) => SyntaxShape::OneOf(
            shapes
                .iter()
                .map(|s| resolve_shape_inner(working_set, s, seen))
                .collect(),
        ),
        SyntaxShape::Closure(Some(shapes)) => SyntaxShape::Closure(Some(
            shapes
                .iter()
                .map(|s| resolve_shape_inner(working_set, s, seen))
                .collect(),
        )),
        SyntaxShape::Keyword(kw, inner) => SyntaxShape::Keyword(
            kw.clone(),
            Box::new(resolve_shape_inner(working_set, inner, seen)),
        ),
        other => other.clone(),
    }
}

/// The completion attached directly to `shape`, following [`SyntaxShape::TypeRef`] aliases.
pub(crate) fn shape_completion(
    working_set: &StateWorkingSet,
    shape: &SyntaxShape,
) -> Option<Completion> {
    let mut seen = HashSet::new();
    let mut current = shape;
    loop {
        match current {
            SyntaxShape::WithCompletion(_, completion) => return Some(completion.item.clone()),
            SyntaxShape::TypeRef(id) if seen.insert(*id) => {
                current = &working_set.get_type_alias(*id).shape;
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

/// Whether `shape` is or resolves to a completion-language [`Sequence`] (without hitting a
/// non-`Sequence` cycle).
pub(crate) fn resolves_to_sequence(working_set: &StateWorkingSet, shape: &SyntaxShape) -> bool {
    let mut seen = HashSet::new();
    shape_has_sequence(working_set, shape, &mut seen)
}

fn shape_has_sequence(
    working_set: &StateWorkingSet,
    shape: &SyntaxShape,
    seen: &mut HashSet<TypeAliasId>,
) -> bool {
    match shape {
        SyntaxShape::Sequence(_) => true,
        SyntaxShape::TypeRef(id) => {
            seen.insert(*id)
                && shape_has_sequence(working_set, &working_set.get_type_alias(*id).shape, seen)
        }
        SyntaxShape::List(inner)
        | SyntaxShape::WithCompletion(inner, _)
        | SyntaxShape::Keyword(_, inner) => shape_has_sequence(working_set, inner, seen),
        SyntaxShape::Record(columns) | SyntaxShape::Table(columns) => columns
            .iter()
            .any(|(_, s)| shape_has_sequence(working_set, s, seen)),
        SyntaxShape::OneOf(shapes) | SyntaxShape::Closure(Some(shapes)) => shapes
            .iter()
            .any(|s| shape_has_sequence(working_set, s, seen)),
        _ => false,
    }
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
    if bytes.starts_with(b"[")
        && bytes.ends_with(b"]")
        && !bytes.iter().any(|b| matches!(b, b'{' | b'(' | b'$'))
    {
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
            op_span: Span::new(span.start - 1, span.start),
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
        let span = Span::new(span.start + close_delim_pos, span.end);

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
    pub(crate) src: Vec<u8>,
    pub(crate) base: usize,
    pub(crate) pos: usize,
}

type SourceTokens = Vec<(Span, SourceToken)>;

/// A word of a delegation source such as `(command --until [";" "+"] --repeat)`.
struct SourceWord {
    text: String,
    span: Span,
    /// Whether the word was written unquoted and starts with `-` (a form flag like `--until`).
    is_flag: bool,
    /// The items and token spans of a `[ … ]` word.
    list: Option<(Vec<String>, SourceTokens)>,
}

impl<'a, 'b> Reader<'a, 'b> {
    pub(crate) fn new(working_set: &'a mut StateWorkingSet<'b>, span: Span) -> Self {
        let src = working_set.get_span_contents(span).to_vec();
        Self {
            working_set,
            src,
            base: span.start,
            pos: 0,
        }
    }

    pub(crate) fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    pub(crate) fn peek_at(&self, at: usize) -> Option<u8> {
        self.src.get(at).copied()
    }

    pub(crate) fn rest(&self) -> &[u8] {
        &self.src[self.pos.min(self.src.len())..]
    }

    pub(crate) fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.base + start, self.base + end)
    }

    pub(crate) fn text(&self, start: usize, end: usize) -> String {
        String::from_utf8_lossy(&self.src[start..end]).into_owned()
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
        while self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    /// Skip whitespace, commas and comments, returning each comment with whether it stands on
    /// a line of its own.
    pub(crate) fn skip_trivia(&mut self) -> Vec<(String, bool)> {
        let mut comments = vec![];
        loop {
            match self.peek() {
                Some(byte) if is_separator(byte) => self.pos += 1,
                Some(b'#') => {
                    let start = self.pos;
                    let standalone = self.src[..start]
                        .rsplit(|byte| *byte == b'\n')
                        .next()
                        .is_some_and(|line| line.iter().all(u8::is_ascii_whitespace));
                    while self.peek().is_some_and(|byte| byte != b'\n') {
                        self.pos += 1;
                    }
                    let comment = self.text(start + 1, self.pos).trim().to_string();
                    comments.push((comment, standalone));
                }
                _ => return comments,
            }
        }
    }

    /// Read a name made of letters, digits, `_` and `-`, returning where it starts and ends.
    pub(crate) fn read_name(&mut self) -> (usize, usize) {
        let start = self.pos;
        while self.peek().is_some_and(is_name_byte) {
            self.pos += 1;
        }
        (start, self.pos)
    }

    /// The index just past the quote that closes the one at `open`.
    pub(crate) fn quote_end(&self, open: usize) -> Option<usize> {
        let quote = self.src[open];
        let mut at = open + 1;
        while at < self.src.len() {
            match self.src[at] {
                b'\\' if quote == b'"' => at += 2,
                byte if byte == quote => return Some(at + 1),
                _ => at += 1,
            }
        }
        None
    }

    /// The index just past the bracket that closes the one at `open`, skipping quoted text.
    pub(crate) fn closing(&self, open: usize) -> Option<usize> {
        let (opener, closer) = match self.src[open] {
            b'(' => (b'(', b')'),
            b'[' => (b'[', b']'),
            b'<' => (b'<', b'>'),
            _ => return None,
        };
        let mut depth = 0usize;
        let mut at = open;
        while at < self.src.len() {
            match self.src[at] {
                b'"' | b'\'' | b'`' => {
                    at = self.quote_end(at)?;
                    continue;
                }
                byte if byte == opener => depth += 1,
                byte if byte == closer => {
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

    /// Like [`Self::closing`], reporting an unclosed bracket and running to the end.
    pub(crate) fn closing_or_report(&mut self, open: usize, closer: &'static str) -> usize {
        match self.closing(open) {
            Some(end) => end,
            None => {
                let open_span = self.span(open, open + 1);
                let end = self.span(self.src.len(), self.src.len());
                self.working_set
                    .error(ParseError::unclosed(closer, open_span, end));
                self.src.len()
            }
        }
    }

    /// The bracket that closes the one at `open`, as the end of what the brackets hold and the
    /// position just past the closer. Unclosed, as a line being written is, both are the end of
    /// the text, and that is reported.
    pub(crate) fn bracket_bounds(&mut self, open: usize, closer: &'static str) -> (usize, usize) {
        match self.closing(open) {
            Some(end) => (end - 1, end),
            None => {
                let end = self.closing_or_report(open, closer);
                (end, end)
            }
        }
    }

    /// Read the quoted string at the current position, returning its text and the bounds of its
    /// contents. Double quotes take the usual escapes.
    pub(crate) fn read_quoted(&mut self) -> Option<(String, usize, usize)> {
        let open = self.pos;
        let Some(end) = self.quote_end(open) else {
            let quote = (self.src[open] as char).to_string();
            let open_span = self.span(open, open + 1);
            let end_span = self.span(self.src.len(), self.src.len());
            self.working_set
                .error(ParseError::unclosed(quote, open_span, end_span));
            self.pos = self.src.len();
            return None;
        };
        let quote = self.src[open];
        let contents = &self.src[open + 1..end - 1];
        let text = if quote == b'"' {
            unescape_double_quoted(contents)
        } else {
            String::from_utf8_lossy(contents).into_owned()
        };
        self.pos = end;
        Some((text, open + 1, end - 1))
    }

    /// The words of the `[ … ]` at the current position, each bare word as written and each
    /// quoted one unquoted, together with the spans of its brackets and words for highlighting.
    pub(crate) fn read_word_list_spanned(&mut self) -> (Vec<String>, Vec<(Span, SourceToken)>) {
        let open = self.pos;
        let (inner_end, end) = self.bracket_bounds(open, "]");
        let mut tokens = vec![(self.span(open, open + 1), SourceToken::List)];
        self.pos += 1;
        let mut items = vec![];
        loop {
            self.skip_trivia();
            if self.pos >= inner_end {
                break;
            }
            let start = self.pos;
            match self.peek() {
                Some(b'"' | b'\'' | b'`') => match self.read_quoted() {
                    Some((text, _, _)) => {
                        tokens.push((self.span(start, self.pos), SourceToken::String));
                        items.push(text);
                    }
                    None => break,
                },
                _ => {
                    while self.pos < inner_end && !self.peek().is_some_and(is_separator) {
                        self.pos += 1;
                    }
                    tokens.push((self.span(start, self.pos), SourceToken::String));
                    items.push(self.text(start, self.pos));
                }
            }
        }
        if inner_end < end {
            tokens.push((self.span(inner_end, end), SourceToken::List));
        }
        self.pos = end;
        (items, tokens)
    }

    /// The words of the `[ … ]` at the current position, each bare word as written and each
    /// quoted one unquoted, and past it.
    pub(crate) fn read_word_list(&mut self) -> Vec<String> {
        self.read_word_list_spanned().0
    }

    /// Parse a type shape and any trailing `@source`.
    ///
    /// The returned span covers the type itself (without `@source`); if a `@source` follows, the
    /// shape is wrapped in [`SyntaxShape::WithCompletion`] carrying the `@source` span.
    /// `in_sequence` is true inside an `extern` body or a `[ … ]` sequence, where forward and
    /// recursive alias references are unrestricted.
    pub(crate) fn parse_shape(&mut self, in_sequence: bool) -> Spanned<SyntaxShape> {
        let start = self.pos;
        let shape = match self.peek() {
            Some(b'[') => SyntaxShape::Sequence(Box::new(self.parse_bracketed())),
            Some(byte) if is_name_byte(byte) => {
                let (name_start, name_end) = self.read_name();
                if self.peek() == Some(b'<') {
                    self.parse_generic(name_start, name_end, in_sequence)
                } else {
                    self.resolve_shape_name(name_start, name_end, in_sequence)
                }
            }
            _ => {
                let span = self.span(self.pos, self.pos);
                self.working_set.error(ParseError::Expected("type", span));
                SyntaxShape::Any
            }
        };
        let shape_span = self.span(start, self.pos);
        let shape = if self.peek() == Some(b'@') {
            let at = self.pos;
            match self.parse_source() {
                Some((completion, tokens)) => SyntaxShape::WithCompletion(
                    Box::new(shape),
                    Box::new(AttachedCompletion {
                        item: completion,
                        span: self.span(at, self.pos),
                        tokens,
                    }),
                ),
                None => shape,
            }
        } else {
            shape
        };
        Spanned {
            item: shape,
            span: shape_span,
        }
    }

    fn resolve_shape_name(&mut self, start: usize, end: usize, in_sequence: bool) -> SyntaxShape {
        let name = self.src[start..end].to_vec();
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
            if in_sequence
                || self
                    .working_set
                    .get_type_alias(id)
                    .shape
                    .has_completion_syntax()
            {
                return SyntaxShape::TypeRef(id);
            }
            return self.working_set.get_type_alias(id).shape.clone();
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
                self.working_set.record_forward_type_ref(id, span, def_span);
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
        let (inner_end, end) = self.bracket_bounds(open, ">");
        let name = self.src[name_start..name_end].to_vec();
        match name.as_slice() {
            b"list" => {
                self.pos = open + 1;
                self.skip_whitespace();
                if self.pos >= inner_end {
                    self.pos = end;
                    return SyntaxShape::List(Box::new(SyntaxShape::Any));
                }
                let inner = self
                    .parse_command_name(inner_end)
                    .unwrap_or_else(|| self.parse_shape(in_sequence).item);
                self.skip_whitespace();
                if self.pos < inner_end {
                    if self.peek() == Some(b',') {
                        let params_span = self.span(open + 1, inner_end);
                        self.working_set.error(ParseError::LabeledError(
                            "expected a single type parameter".into(),
                            "only one parameter allowed".into(),
                            params_span,
                        ));
                        self.pos = end;
                        return SyntaxShape::List(Box::new(SyntaxShape::Any));
                    }
                    let extra = self.span(self.pos, inner_end);
                    self.working_set.error(ParseError::ExtraTokens(extra));
                }
                self.pos = end;
                SyntaxShape::List(Box::new(inner))
            }
            b"record" | b"table" => {
                let columns = self.parse_columns_generic(open, inner_end, end, in_sequence);
                if name.as_slice() == b"record" {
                    SyntaxShape::Record(columns)
                } else {
                    SyntaxShape::Table(columns)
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
                    items.push(self.parse_shape(in_sequence).item);
                    if self.pos == before {
                        break;
                    }
                }
                self.pos = end;
                SyntaxShape::OneOf(items)
            }
            _ => {
                self.pos = end;
                let known_alias = self.working_set.find_type_alias(&name).is_some()
                    || self.working_set.find_type_predecls(&name).next().is_some();
                if known_alias {
                    self.working_set.error(ParseError::TypeAliasWithParams(
                        String::from_utf8_lossy(&name).into_owned(),
                        self.span(open, end),
                    ));
                } else {
                    self.working_set
                        .error(ParseError::UnknownType(self.span(name_start, end)));
                }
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
            let key = match self.peek() {
                Some(b'"' | b'\'' | b'`') => match self.read_quoted() {
                    Some((text, _, _)) => text,
                    None => break,
                },
                _ => {
                    let (key_start, key_end) = self.read_name();
                    self.text(key_start, key_end)
                }
            };
            self.skip_spaces();
            if key.is_empty() {
                let span = self.span(self.pos, self.pos);
                self.working_set
                    .error(ParseError::Expected("`key: type` in record<…>", span));
                break;
            }
            if self.peek() != Some(b':') {
                // Allow `record<name>` without `: type` (defaults to `any`).
                if self.pos >= inner_end
                    || matches!(self.peek(), Some(b',' | b' ' | b'\t' | b'\n' | b'\r'))
                {
                    fields.push((key, SyntaxShape::Any));
                    continue;
                }
                let span = self.span(self.pos, self.pos);
                self.working_set
                    .error(ParseError::Expected("`key: type` in record<…>", span));
                break;
            }
            self.pos += 1;
            self.skip_whitespace();
            if self.pos >= inner_end {
                let span = self.span(self.pos.saturating_sub(1), self.pos);
                self.working_set
                    .error(ParseError::Expected("type after colon", span));
                break;
            }
            let ty = self.parse_shape(in_sequence).item;
            fields.push((key, ty));
        }
        self.pos = end;
        fields.into()
    }

    /// The name of an extern inside `list<…>` (`list<ld>`): a name that is no type but a
    /// command, alone up to `inner_end`, where the `>` is.
    fn parse_command_name(&mut self, inner_end: usize) -> Option<SyntaxShape> {
        let start = self.pos;
        let (name_start, name_end) = self.read_name();
        let name = &self.src[name_start..name_end];
        let alone = (self.src.get(name_end..inner_end))
            .is_some_and(|rest| rest.iter().all(u8::is_ascii_whitespace));
        let is_command = alone
            && !name.is_empty()
            && SequenceBuiltin::from_name(name).is_none()
            && !BUILTIN_TYPE_NAMES.contains(&name)
            && self.working_set.find_type_alias(name).is_none()
            && self.working_set.find_type_predecls(name).next().is_none()
            && self.working_set.find_decl(name).is_some();
        if !is_command {
            self.pos = start;
            return None;
        }
        Some(SyntaxShape::ExternArgv(self.text(name_start, name_end)))
    }

    // --- `@source` parsing ---

    /// What follows `@`, together with any token spans recorded for syntax highlighting.
    pub(crate) fn parse_source(&mut self) -> Option<(Completion, Vec<(Span, SourceToken)>)> {
        let at = self.pos;
        self.pos += 1;
        match self.peek() {
            Some(b'[') => {
                // A list of words offers those words, as written: `@[true false null]`. Records,
                // variables and subexpressions are Nushell's to evaluate.
                if let Some(end) = self.closing(self.pos)
                    && !(self.src[self.pos..end].iter()).any(|b| matches!(b, b'{' | b'(' | b'$'))
                {
                    let (words, tokens) = self.read_word_list_spanned();
                    return Some((Completion::List(NuCow::Owned(words)), tokens));
                }
                let end = self.closing_or_report(self.pos, "]");
                let bytes = self.src[self.pos..end].to_vec();
                let span = self.span(self.pos, end);
                self.pos = end;
                parse_completer(self.working_set, &bytes, span).map(|c| (c, vec![]))
            }
            Some(b'"' | b'\'' | b'`') => {
                let start = self.pos;
                self.read_quoted()?;
                let bytes = self.src[start..self.pos].to_vec();
                let span = self.span(start, self.pos);
                parse_completer(self.working_set, &bytes, span).map(|c| (c, vec![]))
            }
            Some(b'$') => self.parse_const_source(),
            Some(b'(') => self.parse_delegation(),
            Some(byte) if is_name_byte(byte) => self.parse_named_source().map(|c| (c, vec![])),
            _ => {
                let span = self.span(at, self.pos);
                self.working_set
                    .error(ParseError::Expected("completion source after `@`", span));
                None
            }
        }
    }

    /// `.column` and `(k: v, …)` after a source's name.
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
        let (inner_end, end) = self.bracket_bounds(self.pos, ")");
        self.pos += 1;
        let mut fixed = vec![];
        loop {
            self.skip_trivia();
            if self.pos >= inner_end {
                break;
            }
            let (key_start, key_end) = self.read_name();
            self.skip_spaces();
            if key_start == key_end || self.peek() != Some(b':') {
                let span = self.span(self.pos, self.pos);
                self.working_set
                    .error(ParseError::Expected("`column: value`", span));
                break;
            }
            self.pos += 1;
            self.skip_spaces();
            let value = match self.peek() {
                Some(b'"' | b'\'' | b'`') => match self.read_quoted() {
                    Some((text, start, end)) => Spanned {
                        item: text,
                        span: self.span(start, end),
                    },
                    None => break,
                },
                _ => {
                    let start = self.pos;
                    while self.pos < inner_end && !ends_word(self.peek()) {
                        self.pos += 1;
                    }
                    self.spanned(start, self.pos)
                }
            };
            if value.item.is_empty() {
                self.working_set
                    .error(ParseError::Expected("a value", value.span));
                break;
            }
            fixed.push(FixedColumn {
                column: self.spanned(key_start, key_end),
                value,
            });
        }
        self.pos = end;
        fixed
    }

    /// `@NAME`, `@NAME.column`, `@NAME.column(k: v)`.
    fn parse_named_source(&mut self) -> Option<Completion> {
        let (name_start, name_end) = self.read_name();
        let name = self.src[name_start..name_end].to_vec();
        let name_span = self.span(name_start, name_end);
        let (column, fixed) = self.parse_projection();
        let plain = column.is_none() && fixed.is_empty();
        if plain {
            match name.as_slice() {
                b"command" => {
                    return Some(Completion::Delegation(Delegation::Command {
                        until: vec![],
                        repeat: false,
                        lazy: false,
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
        // An extern gives no values: `string@env` beside `extern env` is the builtin table.
        let provider = (self.working_set.find_decl(&name)).filter(|decl_id| {
            !self.working_set.get_decl(*decl_id).is_known_external()
                || BuiltinTable::from_name(&name).is_none()
        });
        let table = if let Some(decl_id) = provider {
            if plain {
                // A command named alone is a completer, as in a `def` signature.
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

    /// `@$name`, `@$name.column`, `@$name.column(k: v)`: a `const` table.
    fn parse_const_source(&mut self) -> Option<(Completion, Vec<(Span, SourceToken)>)> {
        let start = self.pos;
        self.pos += 1;
        let (_, name_end) = self.read_name();
        let name = self.src[start..name_end].to_vec();
        let name_span = self.span(start, name_end);
        let (column, fixed) = self.parse_projection();
        let binding = self.working_set.find_variable(&name).and_then(|var_id| {
            self.working_set
                .get_variable(var_id)
                .const_val
                .clone()
                .map(|val| (var_id, val))
        });
        let Some((var_id, value)) = binding else {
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
            && !vals.iter().any(|val| matches!(val, Value::Record { .. }))
        {
            let words = vals.iter().map(|val| val.coerce_string()).collect();
            return match words {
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

    /// The words between the parentheses at the current position, whose contents end at
    /// `inner_end` and which end at `end`.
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

    /// `(command …)`, `(argv-of …)`, `(script …)`, `(remote …)`, `(labels …)`.
    fn parse_delegation(&mut self) -> Option<(Completion, Vec<(Span, SourceToken)>)> {
        let open = self.pos;
        let (inner_end, end) = self.bracket_bounds(open, ")");
        let words = self.read_source_words(inner_end, end);
        let Some((head, args)) = words.split_first() else {
            self.invalid("An empty source", "", open, end, "");
            return None;
        };
        let mut tokens = vec![(head.span, SourceToken::Keyword)];
        for word in args {
            if let Some((_, list_tokens)) = &word.list {
                tokens.extend_from_slice(list_tokens);
            } else if word.is_flag {
                tokens.push((word.span, SourceToken::Flag));
            } else {
                tokens.push((word.span, SourceToken::String));
            }
        }
        let spanned = |word: &SourceWord| Spanned {
            item: word.text.clone(),
            span: word.span,
        };
        let unexpected = |reader: &mut Self, word: &SourceWord| {
            let span = word.span;
            reader.working_set.error(ParseError::InvalidSequence(
                format!("Unexpected `{}` in `({} …)`", word.text, head.text),
                span,
                "not understood here".into(),
                None,
            ));
        };
        let completion = match head.text.as_str() {
            "command" => {
                let (mut until, mut repeat, mut lazy, mut placeholder) =
                    (vec![], false, false, None);
                let mut args = args.iter();
                while let Some(word) = args.next() {
                    match word.text.as_str() {
                        "--until" => match args.next() {
                            Some(word) => {
                                until = word
                                    .list
                                    .as_ref()
                                    .map(|(items, _)| items.clone())
                                    .unwrap_or_else(|| vec![word.text.clone()])
                            }
                            None => unexpected(self, word),
                        },
                        "--placeholder" => match args.next() {
                            Some(word) => placeholder = Some(word.text.clone()),
                            None => unexpected(self, word),
                        },
                        "--repeat" => repeat = true,
                        "--lazy" => lazy = true,
                        _ => unexpected(self, word),
                    }
                }
                Completion::Delegation(Delegation::Command {
                    until,
                    repeat,
                    lazy,
                    placeholder,
                })
            }
            "argv-of" => {
                let Some(command) = args.first().filter(|word| !word.text.starts_with('-')) else {
                    self.invalid(
                        "`(argv-of …)` needs a command",
                        "",
                        open,
                        end,
                        "`(argv-of ld --split \",\")`",
                    );
                    return None;
                };
                let target = command.text.as_bytes();
                let is_family_member = |name: &[u8]| {
                    name == target
                        || name
                            .strip_prefix(target)
                            .is_some_and(|rest| rest.starts_with(b" "))
                };
                let head = target.split(|&b| b == b' ').next().unwrap_or(target);
                let has_family = self
                    .working_set
                    .extern_family(head)
                    .iter()
                    .any(|(name, _)| is_family_member(name));
                let has_predeclared_family = self.working_set.delta.scope.iter().any(|frame| {
                    frame.predecls.keys().any(|k| is_family_member(k))
                        || frame.overlays.iter().any(|(_, overlay)| {
                            overlay.predecls.keys().any(|k| is_family_member(k))
                        })
                });
                if self.working_set.find_decl(target).is_none()
                    && !has_family
                    && !has_predeclared_family
                {
                    self.working_set
                        .error(ParseError::UnknownCommand(command.span));
                }
                let mut split = None;
                let mut rest = args[1..].iter();
                while let Some(word) = rest.next() {
                    match (word.text.as_str(), rest.next()) {
                        ("--split", Some(by)) => split = Some(by.text.clone()),
                        _ => unexpected(self, word),
                    }
                }
                Completion::Delegation(Delegation::ArgvOf {
                    command: spanned(command),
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
                [destination] => Completion::Delegation(Delegation::Remote {
                    destination: Some(spanned(destination)),
                }),
                [_, extra, ..] => {
                    unexpected(self, extra);
                    return None;
                }
            },
            "labels" => {
                let Some((name, flags)) = args.split_first() else {
                    self.invalid("`(labels …)` needs a ledger name", "", open, end, "");
                    return None;
                };
                let op = match flags {
                    [] => LedgerOp::Available,
                    [flag] if flag.text == "--declare" => LedgerOp::Declare,
                    [flag] if flag.text == "--consume" => LedgerOp::Consume,
                    [flag, ..] => {
                        unexpected(self, flag);
                        return None;
                    }
                };
                Completion::Ledger(Ledger {
                    name: spanned(name),
                    op,
                })
            }
            _ => {
                self.working_set.error(ParseError::InvalidSequence(
                    format!("Unknown source `({} …)`", head.text),
                    head.span,
                    "not a source form".into(),
                    Some(
                        "a parenthesized source is `(command …)`, `(argv-of …)`, \
                         `(script …)`, `(remote …)` or `(labels …)`"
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
fn unescape_double_quoted(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                other => out.push(other as char),
            }
            i += 2;
        } else {
            let s = std::str::from_utf8(&bytes[i..])
                .ok()
                .and_then(|s| s.chars().next());
            match s {
                Some(ch) => {
                    out.push(ch);
                    i += ch.len_utf8();
                }
                None => {
                    out.push(char::REPLACEMENT_CHARACTER);
                    i += 1;
                }
            }
        }
    }
    out
}

/// Parse the right-hand side of `type Name = <rhs>` using the unified type and sequence parser.
///
/// A single unbracketed type (`int`, `record<a: int>`, `int@procs.pid`, `list<ssh-target>`)
/// returns that [`SyntaxShape`] directly. A bracketed sequence `[ … ]` or `|`-separated
/// alternatives return [`SyntaxShape::Sequence`].
pub(crate) fn parse_type_alias_rhs(
    working_set: &mut StateWorkingSet,
    span: Span,
) -> Option<SyntaxShape> {
    let starting_errors = working_set.parse_errors.len();
    let mut reader = Reader::new(working_set, span);
    let start = reader.pos;
    let mut branches = vec![];
    let mut pipes = vec![];
    let mut single_unbracketed: Option<SyntaxShape> = None;

    loop {
        reader.skip_trivia();
        if reader.peek().is_none() {
            if branches.is_empty() {
                reader.working_set.error(ParseError::MissingType(span));
                return None;
            }
            break;
        }
        let branch_start = reader.pos;
        let branch = if reader.peek() == Some(b'[') {
            single_unbracketed = None;
            let mut inner = reader.parse_bracketed();
            if inner.branches.len() == 1 {
                let mut branch = inner.branches.remove(0);
                branch.span = reader.span(branch_start, reader.pos);
                branch
            } else {
                let span = inner.span;
                Branch {
                    elements: vec![Element {
                        kind: ElementKind::Group(Box::new(Group {
                            body: inner,
                            repeat: Repeat::Once,
                            repeat_span: None,
                        })),
                        span,
                        description: String::new(),
                    }],
                    span,
                }
            }
        } else {
            let parsed = reader.parse_shape(false);
            if branches.is_empty() {
                single_unbracketed = Some(parsed.item.clone());
            } else {
                single_unbracketed = None;
            }
            let branch_span = reader.span(branch_start, reader.pos);
            Branch {
                elements: vec![Element {
                    kind: ElementKind::Hole(Hole {
                        name: None,
                        optional: false,
                        rest: false,
                        shape: parsed.item,
                        shape_span: parsed.span,
                    }),
                    span: branch_span,
                    description: String::new(),
                }],
                span: branch_span,
            }
        };
        branches.push(branch);
        reader.skip_trivia();
        match reader.peek() {
            Some(b'|') => {
                single_unbracketed = None;
                pipes.push(reader.span(reader.pos, reader.pos + 1));
                reader.pos += 1;
            }
            None => break,
            Some(_) => {
                let extra = reader.span(reader.pos, reader.src.len());
                reader.working_set.error(ParseError::ExtraTokens(extra));
                break;
            }
        }
    }

    let seq_span = reader.span(start, reader.pos);
    drop(reader);

    if let Some(shape) = single_unbracketed {
        return (working_set.parse_errors.len() == starting_errors).then_some(shape);
    }

    let sequence = Sequence {
        branches,
        pipes,
        span: seq_span,
    };
    let elements: Vec<Element> = sequence
        .branches
        .iter()
        .flat_map(|branch| branch.elements.iter().cloned())
        .collect();
    check_declaration(working_set, &elements, None);
    Some(SyntaxShape::Sequence(Box::new(sequence)))
}

/// Verify deferred type-alias references and predeclared type-scoped route flags after all `type`
/// statements of the current block or module have been parsed.
pub(crate) fn check_block_types(working_set: &mut StateWorkingSet) {
    let (forward_refs, deferred_routes) = working_set.take_block_type_checks();
    let mut errors = Vec::new();

    for forward in forward_refs {
        let alias = working_set.get_type_alias(forward.id);
        let name = alias.name.clone();
        if forward.def_span.contains_span(forward.use_span) {
            if !matches!(alias.shape, SyntaxShape::Sequence(_)) {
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

    for (id, flag) in deferred_routes {
        let alias = working_set.get_type_alias(id);
        let declared = match &alias.shape {
            SyntaxShape::Sequence(sequence) => {
                let mut found = false;
                sequence.visit(&mut |element| {
                    if let ElementKind::Flag(spec) = &element.kind {
                        found |= spec.spellings().contains(&flag.item);
                    }
                });
                found
            }
            _ => false,
        };
        if !declared {
            errors.push(ParseError::RouteFlagNotDeclared {
                parent: alias.name.clone(),
                flag: flag.item,
                span: flag.span,
            });
        }
    }

    for error in errors {
        working_set.error(error);
    }
}

/// The table a source written `@name` names in `working_set`: a `$const` table, a provider, or
/// a builtin table (a command of the name comes first, as when the source is parsed).
pub fn table_named(working_set: &StateWorkingSet, name: &str) -> Option<TableRef> {
    if name.starts_with('$') {
        let var_id = working_set.find_variable(name.as_bytes())?;
        let value = working_set.get_constant(var_id).ok()?;
        return Some(TableRef::Const(Box::new(value.clone())));
    }
    match working_set.find_decl(name.as_bytes()) {
        Some(decl_id) => Some(TableRef::Provider(decl_id)),
        None => BuiltinTable::from_name(name.as_bytes()).map(TableRef::Builtin),
    }
}

/// The columns of a table source and their types, when they are known while parsing: from a
/// provider's declared output (`-> table<name: string, kind: string>`) or a `const` table.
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
                Type::Table(columns) => columns.iter().cloned().collect::<Vec<_>>(),
                Type::List(item) => match &**item {
                    Type::Record(columns) => columns.iter().cloned().collect(),
                    _ => vec![],
                },
                _ => vec![],
            })
            .collect(),
        TableRef::Const(value) => match &**value {
            Value::List { vals, .. } => {
                let mut columns: Vec<(String, Type)> = vec![];
                for val in vals {
                    if let Value::Record { val: record, .. } = val {
                        for (column, value) in record.iter() {
                            if !columns.iter().any(|(name, _)| name == column) {
                                columns.push((column.clone(), value.get_type()));
                            }
                        }
                    }
                }
                columns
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

/// Report a column or fixed key that the source's known columns don't have.
pub(crate) fn check_columns(working_set: &mut StateWorkingSet, source: &TableSource) {
    let Some(columns) = table_columns(working_set, &source.table) else {
        return;
    };
    let named = source
        .column
        .iter()
        .chain(source.fixed.iter().map(|fixed| &fixed.column));
    let mut errors = vec![];
    for column in named {
        if !columns.iter().any(|(name, _)| *name == column.item) {
            errors.push(ParseError::UnknownSourceColumn {
                source_name: source_name(working_set, source),
                column: column.item.clone(),
                columns: columns
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                span: column.span,
            });
        }
    }
    for error in errors {
        working_set.error(error);
    }
}
