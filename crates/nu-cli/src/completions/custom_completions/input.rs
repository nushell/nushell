//! The record a custom completer is handed, built from only the inputs it declares.
//!
//! - `token`: the token being completed, `{text, kind, span}`.
//! - `place`: where in the line that is.
//!   - `cursor`: the byte offset of the cursor.
//!   - `target`: the `{start, end}` range a suggestion replaces.
//!   - `kind`: what is completed (`command`, `flag-name`, `flag-value`, `positional`, ...).
//!   - `flag` (long name, or the short name of a short-only flag) or `index` (position), and
//!     `shape` (the declared type, as a string), where a value is completed.
//!   - `arguments`: where an argument of a call is completed, the call's other arguments known
//!     before it runs, keyed by the parameter they bind.
//!   - `command`: the words of the command the cursor is in.
//!   - `input`: the type of what is piped into the command, and its columns where it has any.
//! - `buffer`: the line up to the cursor.
//!
//! A completer is told the same of a command of the shell and of an `extern`, but the two are
//! read differently. The parser binds the words of a command of the shell as the command will,
//! so [`Reading::parsed`] reads the parse. An `extern` declares the words of a program, which
//! the parser leaves as they are written, so [`Reading::declared`] reads what the declaration
//! makes of them; and as a program is given words, the arguments of one are strings.

use crate::completions::{
    Context,
    base::span_record,
    completer::{Level, ResolvedCursor, external_program, is_flag_text},
    declared, to_reedline_span,
};
use nu_completion::{Asked, At, Bound, Said, Site};
use nu_parser::{FlatShape, TokenContents, cursor, flatten_expression, lex};
use nu_protocol::{
    Record, Signature, Span, SyntaxShape, Type, Value,
    ast::{Argument, Call, Expr, Expression, FlagRef, Slot},
    eval_const::eval_constant,
    record,
};
use std::ops::Range;

/// Token kind and span.
struct Token {
    /// `head`, `flag`, `block`, or `value`.
    kind: &'static str,
    /// Byte range the token occupies on the line; absent for alias-expanded tokens.
    at: Option<(usize, usize)>,
}

impl Token {
    /// A token spanning `start..end` of the line.
    fn on_line(
        buffer: &str,
        (start, end): (usize, usize),
        is_first: bool,
        is_flag_shape: bool,
    ) -> Self {
        Self {
            kind: Self::classify(
                buffer.get(start..end).unwrap_or_default(),
                is_first,
                is_flag_shape,
            ),
            at: Some((start, end)),
        }
    }

    /// A token an alias expansion produced.
    fn expanded(text: &str, is_first: bool, is_flag_shape: bool) -> Self {
        Self {
            kind: Self::classify(text, is_first, is_flag_shape),
            at: None,
        }
    }

    /// The closure or subexpression the cursor descends into.
    fn nesting(range: (usize, usize)) -> Self {
        Self {
            kind: "block",
            at: Some(range),
        }
    }

    /// Classifies the token strictly based on position and shape.
    fn classify(text: &str, is_first: bool, is_flag_shape: bool) -> &'static str {
        if is_first {
            "head"
        } else if is_flag_shape || is_flag_text(text) {
            "flag"
        } else {
            "value"
        }
    }
}

/// The tokens of one context's command.
fn context_tokens(context: &Context, level: &Level) -> Vec<Token> {
    let cursor = context.buffer.len();
    let element_span = level.element.map(|element| element.span);

    let mut tokens: Vec<Token> = Vec::new();

    let flattened = level
        .element
        .map(|element| flatten_expression(context.working_set, element))
        .unwrap_or_default();

    let mut previous_span = None;

    for (token_span, shape) in &flattened {
        // Break exactly when we cross into nested territory.
        if level
            .descent
            .is_some_and(|descent| token_span.start >= descent.start)
        {
            break;
        }

        // Bypass zero-width or duplicated implicit variable spans cleanly.
        if token_span.start >= token_span.end || previous_span == Some(*token_span) {
            continue;
        }
        previous_span = Some(*token_span);

        let contents = context.working_set.get_span_contents(*token_span);
        if contents.iter().all(u8::is_ascii_whitespace) {
            continue;
        }

        let on_line = (token_span.within_text(context.offset))
            .filter(|_| element_span.is_some_and(|element| element.contains_span(*token_span)));

        let is_first = tokens.is_empty();
        let is_flag_shape = matches!(shape, FlatShape::Flag);

        if let Some(Range { start, end }) = on_line {
            if start >= cursor {
                continue;
            }
            tokens.push(Token::on_line(
                context.buffer,
                (start, end.min(cursor)),
                is_first,
                is_flag_shape,
            ));
        } else {
            let text = String::from_utf8_lossy(contents);
            tokens.push(Token::expanded(&text, is_first, is_flag_shape));
        }
    }

    if let Some(descent) = level.descent {
        let start = descent.start.saturating_sub(context.offset);
        let end = descent.end.saturating_sub(context.offset).min(cursor);
        tokens.push(Token::nesting((start, end)));
        return tokens;
    }

    if locate(&tokens, cursor).is_none() {
        // Tokens are in the order of the line, so the last that is on it ends last.
        let last_end = tokens
            .iter()
            .filter_map(|token| token.at)
            .next_back()
            .map(|(_, end)| end)
            .unwrap_or(0);
        let replacing = to_reedline_span(context.span, context.offset);
        let start = replacing.start.max(last_end).min(cursor);

        tokens.push(Token::on_line(
            context.buffer,
            (start, cursor),
            tokens.is_empty(),
            false,
        ));
    }

    tokens
}

/// The token `offset` falls in, and its byte offset within that token.
fn locate(tokens: &[Token], offset: usize) -> Option<(usize, usize)> {
    tokens.iter().enumerate().find_map(|(index, token)| {
        let (start, end) = token.at?;
        (start..=end)
            .contains(&offset)
            .then_some((index, offset - start))
    })
}

/// The call the level is in and its signature.
fn call_of<'a>(context: &Context, level: &Level<'a>) -> Option<(&'a Call, Signature)> {
    let Expr::Call(call) = &level.element?.expr else {
        return None;
    };
    Some((call, context.working_set.get_decl(call.decl_id).signature()))
}

/// Return the declared shape for the argument under the cursor.
fn expected_shape(signature: &Signature, cursor: ResolvedCursor) -> Option<SyntaxShape> {
    match cursor {
        ResolvedCursor::Call(Slot::Positional(index)) => signature
            .get_positional(index)
            .map(|positional| positional.shape.clone()),
        // `flag` may be either the long name or a short-only flag.
        ResolvedCursor::Call(Slot::FlagValue(flag)) => signature
            .get_long_flag(flag)
            .or_else(|| {
                flag.chars()
                    .next()
                    .and_then(|c| signature.get_short_flag(c))
            })
            .and_then(|flag| flag.arg),
        _ => None,
    }
}

/// Each argument of `call`, and the name of the parameter of `signature` that it binds, where it
/// binds one.
fn parameters<'a>(
    call: &'a Call,
    signature: &'a Signature,
) -> impl Iterator<Item = (&'a Argument, Option<&'a str>)> {
    let rest = signature.rest_positional.as_ref();
    let mut positionals =
        (signature.required_positional.iter()).chain(&signature.optional_positional);
    call.arguments.iter().map(move |argument| {
        let parameter = match argument {
            Argument::Positional(_) | Argument::Unknown(_) => {
                positionals.next().or(rest).map(|found| found.name.as_str())
            }
            Argument::Spread(_) => rest.map(|found| found.name.as_str()),
            Argument::Named((long, short, _)) => {
                Some(FlagRef::from_named(long, short.as_ref()).name())
            }
        };
        (argument, parameter)
    })
}

/// The arguments of `call` known before it runs, by the parameter they bind.
///
/// - A positional maps to its value, and the rest parameter to a list of its values.
/// - A flag maps by long name, or by short name when it has only a short one; a switch maps to
///   `true`, and a flag with a value to that value.
/// - A value is its constant evaluation where there is one, else its source text.
/// - The argument under the cursor is left out, as it is what is being completed.
fn call_arguments(
    context: &Context,
    call: &Call,
    signature: &Signature,
    cursor: ResolvedCursor,
) -> Record {
    let span = context.span;
    let at = context.offset + context.buffer.len();
    let value_of = |expression: &Expression| {
        eval_constant(context.working_set, expression).unwrap_or_else(|_| {
            let text = context.working_set.get_span_contents(expression.span);
            Value::string(String::from_utf8_lossy(text), span)
        })
    };

    let rest_name = (signature.rest_positional.as_ref()).map(|parameter| parameter.name.as_str());
    let (mut arguments, mut rest) = (Record::new(), Vec::new());
    for (argument, parameter) in parameters(call, signature) {
        // A flag still awaiting its value is the one completed, though the cursor is past it.
        let completed = argument.span().touches(at)
            || matches!(
                (argument, cursor),
                (Argument::Named((_, _, None)), ResolvedCursor::Call(Slot::FlagValue(flag)))
                    if parameter == Some(flag)
            );
        if completed {
            continue;
        }
        let value = match argument {
            Argument::Positional(word) | Argument::Unknown(word) => value_of(word),
            Argument::Spread(word) => match value_of(word) {
                Value::List { vals, .. } => {
                    rest.extend(vals);
                    continue;
                }
                other => other,
            },
            Argument::Named((_, _, Some(word))) => value_of(word),
            Argument::Named(_) => Value::bool(true, span),
        };
        match parameter.filter(|name| Some(*name) != rest_name) {
            Some(name) => {
                arguments.insert(name, value);
            }
            None => rest.push(value),
        }
    }

    if let Some(name) = rest_name.filter(|_| !rest.is_empty()) {
        arguments.insert(name, Value::list(rest, span));
    }
    arguments
}

/// What a call makes of the word that is completed: the parameter the word is for, and what
/// the words before it give the others.
struct Reading<'a> {
    cursor: ResolvedCursor<'a>,
    /// The declared type of the parameter, where the word is a value of one.
    shape: Option<String>,
    /// The other arguments, where an argument is completed: present though maybe empty, so
    /// that `$place.arguments.x?` needs no guard.
    arguments: Option<Record>,
}

impl<'a> Reading<'a> {
    /// What the parser makes of the call of `level`.
    fn parsed(context: &Context, level: &Level<'a>) -> Self {
        let cursor = level.cursor;
        let call = call_of(context, level);
        let completes_argument = matches!(cursor, ResolvedCursor::Call(_));
        Self {
            cursor,
            shape: call
                .as_ref()
                .and_then(|(_, signature)| expected_shape(signature, cursor))
                .map(|shape| shape.to_string()),
            arguments: call
                .filter(|_| completes_argument)
                .map(|(call, signature)| call_arguments(context, call, &signature, cursor)),
        }
    }

    /// What a declaration makes of a call, whose words are on `buffer`. `None` where it has no
    /// place for the word.
    fn declared(site: &'a Site, buffer: &str, span: Span) -> Option<Self> {
        let cursor = ResolvedCursor::Call(match site.at.as_ref()? {
            At::FlagName => Slot::FlagName,
            At::FlagValue { flag } => Slot::FlagValue(flag.as_str()),
            At::Positional { index, .. } => Slot::Positional(*index),
        });
        let said = |said: &Said| {
            let text = match said {
                Said::Text(text) => text,
                Said::Code(at) => buffer.get(at.clone()).unwrap_or_default(),
            };
            Value::string(text, span)
        };
        let arguments = site.arguments.iter().map(|given| {
            let value = match &given.bound {
                Bound::Switch(on) => Value::bool(*on, span),
                Bound::One(one) => said(one),
                Bound::Many(all) => Value::list(all.iter().map(said).collect(), span),
            };
            (given.parameter.clone(), value)
        });
        Some(Self {
            cursor,
            shape: site.shape.as_ref().map(|shape| shape.to_string()),
            arguments: Some(arguments.collect()),
        })
    }
}

/// What the declaration of a program makes of the call of `level`, which runs the program by
/// its name or as one (`^git`).
fn declared_site(context: &Context, level: &Level) -> Option<Site> {
    let working_set = context.working_set;
    let (at, base) = (context.offset + context.buffer.len(), context.offset);
    match &level.element?.expr {
        Expr::Call(call) if working_set.get_decl(call.decl_id).is_known_external() => {
            let (atoms, hole, typed) = cursor::native_atoms(working_set, call, at, base);
            declared::site_of_atoms(working_set, &atoms, hole, typed)
        }
        Expr::ExternalCall(head, arguments) => {
            let (mut atoms, hole, typed) =
                cursor::external_atoms(working_set, head, arguments, at, base);
            let program = external_program(working_set, head);
            atoms.first_mut()?.text = Some(&program);
            declared::site_of_atoms(working_set, &atoms, hole, typed)
        }
        _ => None,
    }
}

/// The byte of the line at which what the call at the cursor gives its parameter `name` begins:
/// the first word given to it, which is the word at the cursor where none is before. A
/// completer that hands the rest of a line back names the parameter the rest is given to, and
/// so reads no line itself.
pub(crate) fn given_from(context: &Context, name: &str) -> Option<usize> {
    let level = context.contexts().last()?;
    let target = to_reedline_span(context.span, context.offset).start;
    if let Some(site) = declared_site(context, level) {
        let at_cursor = || (site.at.as_ref()?.parameter()? == name).then_some(target);
        return site.start_of(name).or_else(at_cursor);
    }

    let (call, signature) = call_of(context, level)?;
    let before = parameters(call, &signature)
        .filter(|(_, parameter)| *parameter == Some(name))
        .find_map(|(argument, _)| {
            let word = match argument {
                Argument::Positional(word) | Argument::Unknown(word) | Argument::Spread(word) => {
                    word
                }
                Argument::Named((_, _, value)) => value.as_ref()?,
            };
            // A word that an alias brought with it is not on the line.
            word.span.start.checked_sub(context.offset)
        });
    before.or_else(|| {
        let parameter = match level.cursor {
            ResolvedCursor::Call(Slot::Positional(index)) => &signature.get_positional(index)?.name,
            ResolvedCursor::Call(Slot::FlagValue(flag)) => flag,
            _ => return None,
        };
        (parameter == name).then_some(target)
    })
}

/// Where on the line a completer is asked, as `place` tells it.
struct Place<'a> {
    /// The byte offset of the cursor.
    cursor: usize,
    /// The range a suggestion replaces.
    target: reedline::Span,
    /// What the call the cursor is in makes of the word there, where it is in one.
    reading: Option<Reading<'a>>,
    /// The words of the command the cursor is in, so that a completer need not parse the line.
    command: Value,
    /// The type of what is piped into the command.
    piped: Option<&'a Type>,
}

impl Place<'_> {
    fn into_value(self, span: Span) -> Value {
        let mut place = record! {
            "cursor" => Value::int(self.cursor as i64, span),
            "target" => span_record(self.target, span),
        };
        if let Some(reading) = self.reading {
            place.extend(reading.cursor.into_record(span));
            if let Some(shape) = reading.shape {
                place.insert("shape", Value::string(shape, span));
            }
            if let Some(arguments) = reading.arguments {
                place.insert("arguments", Value::record(arguments, span));
            }
        }
        place.insert("command", self.command);
        place.insert("input", input_record(self.piped, span));
        Value::record(place, span)
    }
}

/// What a completer is told of what is `piped` into the command: its type, and the name and the
/// type of each column it has.
pub(crate) fn input_record(piped: Option<&Type>, span: Span) -> Value {
    let piped = piped.unwrap_or(&Type::Nothing);
    let said = |ty: &Type| Value::string(ty.to_string(), span);
    let mut input = record! { "type" => said(piped) };
    let columns = piped.own_columns().into_iter().map(|(name, ty)| {
        let column = record! { "name" => Value::string(name, span), "type" => said(&ty) };
        Value::record(column, span)
    });
    let columns: Vec<_> = columns.collect();
    if !columns.is_empty() {
        input.push("columns", Value::list(columns, span));
    }
    Value::record(input, span)
}

/// What a command that an `extern` reads its values from is told of the place it is `asked`, as
/// the parameter `name` that it declares: `token`, `place` or `buffer`.
pub(crate) fn asked_input(
    name: &str,
    asked: &Asked<'_>,
    buffer: &str,
    piped: Option<&Type>,
) -> Option<Value> {
    let span = Span::unknown();
    let target = reedline::Span::new(asked.span.start, asked.span.end);
    match name {
        "token" => {
            let kind = if is_flag_text(asked.typed) {
                "flag"
            } else {
                "value"
            };
            let token = record! {
                "text" => Value::string(asked.typed, span),
                "kind" => Value::string(kind, span),
                "span" => span_record(target, span),
            };
            Some(Value::record(token, span))
        }
        "place" => {
            let words = asked.words.iter().map(|word| Value::string(*word, span));
            let place = Place {
                cursor: buffer.len(),
                target,
                reading: Reading::declared(&asked.site, buffer, span),
                command: Value::list(words.collect(), span),
                piped,
            };
            Some(place.into_value(span))
        }
        "buffer" => Some(Value::string(buffer, span)),
        _ => None,
    }
}

/// Which of `token`, `place`, and `buffer` a completer asked for. The input record is
/// overloaded on this: each field is computed and handed over only when it is declared, so a
/// completer is never given -- and never pays for -- a field it did not ask for.
#[derive(Debug, Clone, Copy)]
pub struct DeclaredInputs {
    pub token: bool,
    pub place: bool,
    pub buffer: bool,
}

impl DeclaredInputs {
    /// Every field; what `commandline complete --input` reports for inspection.
    pub fn all() -> Self {
        Self {
            token: true,
            place: true,
            buffer: true,
        }
    }

    /// The recognized input fields a completer's signature declares as positionals.
    pub(crate) fn from_signature(signature: &Signature) -> Self {
        let declares = |name: &str| {
            signature
                .required_positional
                .iter()
                .chain(&signature.optional_positional)
                .any(|positional| positional.name == name)
        };
        Self {
            token: declares("token"),
            place: declares("place"),
            buffer: declares("buffer"),
        }
    }
}

/// Token text/span/kind for replacement range.
fn token_value(context: &Context) -> Value {
    let span = context.span;
    let replacing = to_reedline_span(span, context.offset);
    let tokens = context
        .contexts()
        .last()
        .map(|level| context_tokens(context, level))
        .unwrap_or_default();

    let kind = locate(&tokens, context.buffer.len())
        .map(|(index, _)| index)
        .or_else(|| tokens.len().checked_sub(1))
        .and_then(|index| tokens.get(index))
        .map_or("value", |token| token.kind);

    let (start, end) = (replacing.start, replacing.end.min(context.buffer.len()));
    let text = context.buffer.get(start..end).unwrap_or_default();

    Value::record(
        record! {
            "text" => Value::string(text, span),
            "kind" => Value::string(kind, span),
            "span" => span_record(reedline::Span::new(start, end), span),
        },
        span,
    )
}

/// The place of the cursor of `context`.
fn place_of(context: &Context) -> Value {
    let level = context.contexts().last();
    let site = level.and_then(|level| declared_site(context, level));
    let reading = level.map(|level| {
        site.as_ref()
            .and_then(|site| Reading::declared(site, context.buffer, context.span))
            .unwrap_or_else(|| Reading::parsed(context, level))
    });
    Place {
        cursor: context.buffer.len(),
        target: to_reedline_span(context.span, context.offset),
        reading,
        command: command_tokens(context),
        piped: context.piped(),
    }
    .into_value(context.span)
}

/// Record for completer with only declared fields.
pub(crate) fn completer_input(context: &Context, wanted: DeclaredInputs) -> Value {
    let span = context.span;
    let mut record = Record::new();

    if wanted.token {
        record.insert("token", token_value(context));
    }
    if wanted.place {
        record.insert("place", place_of(context));
    }
    if wanted.buffer {
        record.insert("buffer", Value::string(context.buffer, span));
    }

    Value::record(record, span)
}

/// The text of the command up to the cursor: the first positional of a completer that declares
/// none of `token`, `place` and `buffer`.
pub(crate) fn legacy_context(context: &Context) -> Value {
    let cursor = context.offset + context.buffer.len();
    let start = context
        .contexts()
        .last()
        .and_then(|level| level.element)
        .map(|element| element.span.start)
        .unwrap_or(cursor)
        .clamp(context.offset, cursor);
    let text = String::from_utf8_lossy(
        context
            .working_set
            .get_span_contents(Span::new(start, cursor)),
    )
    .into_owned();
    Value::string(text, context.span)
}

/// Buffer-relative cursor, i.e. the old second positional (`pos`/`position`).
pub(crate) fn legacy_pos(context: &Context) -> Value {
    Value::int(context.buffer.len() as i64, context.span)
}

/// Tokens of the command the cursor is in, plus `""` for a trailing empty slot.
///
/// Backs `place.command`; also the legacy `spans` value. One shell word per
/// argument (`foo {|x| $x } fil` is `[foo, "{|x| $x }", fil]`, never empty.
pub(crate) fn command_tokens(context: &Context) -> Value {
    PlaceCommand::of(context).into_value(context.span)
}

/// The words of the command the cursor is in, as [`command_tokens`] has them.
pub(crate) fn command_words(context: &Context) -> Vec<String> {
    PlaceCommand::of(context).0
}

/// argv of the command the cursor is in. Always non-empty, with a trailing `""`
/// iff the cursor sits on an empty slot, so `$place.command.0` never index-errors.
struct PlaceCommand(Vec<String>);

impl PlaceCommand {
    fn of(context: &Context) -> Self {
        let words = Words::of(context);
        let mut argv: Vec<String> = match context.contexts().last().and_then(|level| level.element)
        {
            Some(element) => match &element.expr {
                // A call's arguments are its words as typed: the parse splits a cluster such as
                // `-vp` into one flag per letter, and leaves out words that are no flag of its.
                // An alias that brings arguments of its own is read from the parse, which has
                // them.
                Expr::Call(call) if !words.spliced(call, element.span) => {
                    words.typed(call, element.span)
                }
                Expr::Call(call) => words.call(call),
                Expr::ExternalCall(head, args) => words.external(head, args),
                // A bare word, variable, or cell path is its own command.
                _ => words.word(element.span).into_iter().collect(),
            },
            None => Vec::new(),
        };
        if context.span.is_empty() && !matches!(argv.last(), Some(w) if w.is_empty()) {
            argv.push(String::new());
        }
        if argv.is_empty() {
            argv.push(String::new());
        }
        Self(argv)
    }

    fn into_value(self, span: Span) -> Value {
        Value::list(
            self.0
                .into_iter()
                .map(|word| Value::string(word, span))
                .collect(),
            span,
        )
    }
}

/// One argument (the one at `index` in `call`) as zero to two shell words: flags
/// stay whole (`--flag=value`) or split (`--flag value`); everything else is one
/// word or skipped when empty.
fn arg_pair(
    words: &Words,
    call: &nu_protocol::ast::Call,
    index: usize,
    arg: &nu_protocol::ast::Argument,
) -> [Option<String>; 2] {
    use nu_protocol::ast::Argument;
    match arg {
        Argument::Positional(e) | Argument::Unknown(e) => [words.word(e.span), None],
        Argument::Spread(e) => [words.spread(e.span), None],
        Argument::Named((long, short, value)) => {
            // Each flag of a short flag batch such as `-la` has its own span (#12925).
            // The first flag reads as the whole batch; the others add only their value.
            let batch = call.flag_word(index).unwrap_or(long.span);
            if batch.start < long.span.start {
                return [None, value.as_ref().and_then(|v| words.word(v.span))];
            }
            // Long and short cover the same source text; reading both would double it.
            let long_word = words.word(batch);
            let (flag_span, flag) = match (long_word, short) {
                (Some(flag), _) => (batch, flag),
                (None, Some(short)) => match words.word(short.span) {
                    Some(flag) => (short.span, flag),
                    None => return [None, value.as_ref().and_then(|v| words.word(v.span))],
                },
                (None, None) => return [None, value.as_ref().and_then(|v| words.word(v.span))],
            };
            let Some(value) = value else {
                return [Some(flag), None];
            };
            // Joined (`--flag=value`, gap `=`) is one word; spaced gaps are two,
            // so `--flag foo=bar` never collapses even though the value holds `=`.
            if words.spaced(flag_span.end, value.span.start) {
                [Some(flag), words.word(value.span)]
            } else {
                [words.word(arg.span()), None]
            }
        }
    }
}

/// Shell words read off working-set spans. Only the line up to the cursor is parsed,
/// so every span an element holds lies on it, except the arguments the parser splices
/// in from an alias definition, and those are part of the argv too: `gco ma` is
/// `git checkout ma` to a completer. `None` means an empty (synthetic) span.
struct Words<'a> {
    working_set: &'a nu_protocol::engine::StateWorkingSet<'a>,
}

impl<'a> Words<'a> {
    fn of(context: &'a Context) -> Self {
        Self {
            working_set: context.working_set,
        }
    }

    /// argv of an internal call. The parser resolved an alias head to its target
    /// declaration and spliced the definition's arguments in ahead of the typed ones,
    /// so the declared name plus every argument is the expansion: `ll x` is `ls -l x`.
    /// Nested aliases were flattened the same way when the definition was parsed.
    fn call(&self, call: &nu_protocol::ast::Call) -> Vec<String> {
        let head = self.working_set.get_decl(call.decl_id).name().to_string();
        std::iter::once(head)
            .chain(
                call.arguments.iter().enumerate().flat_map(|(index, arg)| {
                    arg_pair(self, call, index, arg).into_iter().flatten()
                }),
            )
            .collect()
    }

    /// argv of an external call. An alias head keeps the target on the expression while
    /// its span still reads the alias name, so the expression wins; a `$var` or `(...)`
    /// head has no fixed name and reads as typed. `^name` never resolves an alias, and
    /// the sigil sits outside the head span.
    fn external(
        &self,
        head: &nu_protocol::ast::Expression,
        args: &[nu_protocol::ast::ExternalArgument],
    ) -> Vec<String> {
        use nu_protocol::ast::ExternalArgument;
        let head = match &head.expr {
            Expr::String(name) | Expr::GlobPattern(name, _) => Some(name.clone()),
            _ => self.word(head.span),
        };
        head.into_iter()
            .chain(args.iter().filter_map(|arg| match arg {
                ExternalArgument::Regular(e) => self.word(e.span),
                ExternalArgument::Spread(e) => self.spread(e.span),
            }))
            .collect()
    }

    /// Whether `call`, written at `span`, has arguments an alias brought in from elsewhere.
    fn spliced(&self, call: &nu_protocol::ast::Call, span: Span) -> bool {
        call.arguments
            .iter()
            .any(|arg| !span.contains_span(arg.span()))
    }

    /// argv of `call` as typed at `span`: its declared name as one word, as [`Self::call`] has
    /// it, then the shell words after its head, as the lexer splits them.
    fn typed(&self, call: &nu_protocol::ast::Call, span: Span) -> Vec<String> {
        let head = self.working_set.get_decl(call.decl_id).name().to_string();
        let after = Span::new(call.head.end.min(span.end), span.end);
        let text = self.working_set.get_span_contents(after);
        let (tokens, _) = lex(text, after.start, &[], &[], true);
        std::iter::once(head)
            .chain(
                tokens
                    .into_iter()
                    .filter(|token| token.contents == TokenContents::Item)
                    .filter_map(|token| self.word(token.span)),
            )
            .collect()
    }

    fn word(&self, span: Span) -> Option<String> {
        if span.start >= span.end {
            return None;
        }
        let text = String::from_utf8_lossy(self.working_set.get_span_contents(span)).into_owned();
        (!text.is_empty()).then_some(text)
    }

    /// Whether the gap between a flag and its value holds whitespace: the
    /// shell-word boundary (`=`-joined gaps hold only `=`).
    fn spaced(&self, flag_end: usize, value_start: usize) -> bool {
        flag_end < value_start
            && self
                .working_set
                .get_span_contents(Span::new(flag_end, value_start))
                .iter()
                .any(u8::is_ascii_whitespace)
    }

    /// A spread as one word, keeping the `...` prefix that lives outside the
    /// inner span (`...$args`, not `$args`).
    fn spread(&self, inner: Span) -> Option<String> {
        let mut word = self.word(inner)?;
        if inner.start >= 3
            && self
                .working_set
                .get_span_contents(Span::new(inner.start - 3, inner.start))
                == b"..."
        {
            word.insert_str(0, "...");
        }
        Some(word)
    }
}
