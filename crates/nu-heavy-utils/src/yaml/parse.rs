//! YAML parsing.
//!
//! This module implements the YAML parser at a low level by using
//! [`granit_parser`](serde_saphyr::granit_parser) instead of the higher-level
//! [`serde_saphyr`] data types.
//!
//! This lets us be a lot more precise and makes it easier to differentiate between
//! YAML 1.1 and 1.2 spec compliance.
//!
//! Only the high-level parsing API should be exposed.
//! Internal changes should not be considered public API.
//!
//! For parsing scalar values, we use the regexes from the
//! [types of the 1.1 spec](https://yaml.org/type/).
//! These usually allow a lot more complex formats than 1.2, so they need to be split
//! carefully.
//!
//! For 1.2 scalars, we refer to the
//! [core schema of YAML](https://yaml.org/spec/1.2.2/#103-core-schema).
//!
//! Throughout these functions, we refer to two different spans:
//!
//! - `yaml_span` points to the span in the input string.
//!   Errors caused by bad YAML in any way should use this span.
//! - `parser_span` points to the parser or implementation span.
//!   Errors caused by the parser or by our implementation, but while handling
//!   otherwise correct YAML, should use this span instead.
//!   For example, this applies when we don't support a certain syntax yet.
//!
//! This documentation is private to the implementors, as this module itself is not
//! public.
//! Only [`parse`], [`ParseOptions`], and their field types are public.

use crate::{
    merge::{Merge, MergeStrategy},
    yaml::{
        KnownTag, Spec, UnknownTagError,
        error::{InternalParserError, NodeKind, ParseError, TimestampIssue},
    },
};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64_STANDARD};
use jiff::{civil, tz::Offset};
use nu_protocol::{
    DateTime, FromValue, Range, Record, ShellError, Signals, Span, Spanned, Type, Value,
    ast::CellPath, record,
};
use nu_utils::location::Location;
use regex::{Captures, Regex};
use serde_saphyr::granit_parser::{
    Event, Parser, ScalarStyle, StrInput, StructureStyle, Tag, YamlVersion,
};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    num::NonZeroUsize,
    str::FromStr,
    sync::LazyLock,
    time::Duration,
};

/// Options for parsing YAML.
///
/// Use this to configure how the parser works.
///
/// This type provides builder-style setters directly, so options can be chained while building it.
///
/// ```rust
/// # use nu_heavy_utils::yaml::*;
/// #
/// let options = ParseOptions::default()
///     .with_multiple(ParseMultiple::ForceList)
///     .with_spec(Spec::V1_1)
///     .with_ignore_tags(true);
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, Default)]
pub struct ParseOptions {
    /// Keep the original styles of parsed values.
    ///
    /// This allows serializing them later in the same style they were written in.
    #[deprecated = "not implemented yet"]
    pub keep_styles: bool,

    /// Configure how multiple documents in a YAML stream are handled.
    pub multiple: ParseMultiple,

    /// Force one YAML spec for every document.
    ///
    /// `None` follows each document's `%YAML` directive, and YAML 1.2 without one.
    pub spec: Option<Spec>,

    /// Ignore any tags found during parsing.
    ///
    /// This also ignores Nushell's custom tags.
    /// Type hints from those tags are removed, so this returns basic types instead of more complex
    /// variants like [`Value::CellPath`].
    pub ignore_tags: bool,

    /// Configure how plain scalar keys are handled.
    pub key_resolution: KeyResolution,

    /// Signals for the ranges in the text, so counting through or comparing them later stops on
    /// Ctrl-C, as it does for ranges written in code.
    pub signals: Option<Signals>,
}

impl ParseOptions {
    /// Sets [`keep_styles`](Self::keep_styles).
    #[must_use]
    #[deprecated = "not implemented yet"]
    #[allow(deprecated)]
    pub fn with_keep_styles(mut self, value: bool) -> Self {
        self.keep_styles = value;
        self
    }

    /// Sets [`multiple`](Self::multiple).
    #[must_use]
    pub fn with_multiple(mut self, value: ParseMultiple) -> Self {
        self.multiple = value;
        self
    }

    /// Sets [`spec`](Self::spec).
    #[must_use]
    pub fn with_spec(mut self, value: impl Into<Option<Spec>>) -> Self {
        self.spec = value.into();
        self
    }

    /// Sets [`ignore_tags`](Self::ignore_tags).
    #[must_use]
    pub fn with_ignore_tags(mut self, value: bool) -> Self {
        self.ignore_tags = value;
        self
    }

    /// Sets [`key_resolution`](Self::key_resolution).
    #[must_use]
    pub fn with_key_resolution(mut self, value: KeyResolution) -> Self {
        self.key_resolution = value;
        self
    }

    /// Sets [`signals`](Self::signals).
    #[must_use]
    pub fn with_signals(mut self, value: Signals) -> Self {
        self.signals = Some(value);
        self
    }
}

/// Configure how multiple documents in a YAML stream are handled.
#[derive(Debug, Clone, Copy, Default, FromValue)]
pub enum ParseMultiple {
    /// Use the default automatic behavior.
    ///
    /// A single document is returned directly.
    /// If the YAML input contains multiple documents, they are returned as a list.
    #[default]
    #[nu_value(rename = "auto")]
    Auto,

    /// Always return a list.
    ///
    /// Even a single document is wrapped in a list.
    #[nu_value(rename = "list")]
    ForceList,

    /// Always return a single document.
    ///
    /// If multiple documents are found, an error is returned.
    #[nu_value(rename = "single")]
    ForceSingle,
}

/// How plain scalar mapping keys are handled when they resolve to non-string values.
///
/// YAML plain scalars can resolve to values other than strings, such as `null`, booleans,
/// or numbers.
/// A [`Record`] cannot represent those values as mapping keys.
///
/// By default, such keys are rejected.
/// For compatibility with looser YAML usage, [`KeyResolution::Verbatim`] can instead keep the
/// original plain scalar text as the key.
#[derive(Debug, Clone, Copy, Default, FromValue, PartialEq, Eq)]
#[nu_value(rename_all = "snake_case")]
pub enum KeyResolution {
    /// Reject plain scalar keys that resolve to non-string values.
    #[default]
    Strict,

    /// Use the plain scalar source text as the key when it would resolve to a non-string value.
    ///
    /// This is more compatible with loose YAML usage, but does not fully preserve YAML's data model.
    Verbatim,
}

/// Parse a YAML string into a [`Value`].
///
/// See [`ParseOptions`] for behavior that can change how YAML is interpreted.
/// `yaml` provides the input span for source errors, `span` is used for parser
/// errors and parsed values.
pub fn parse(yaml: Spanned<&str>, span: Span, options: ParseOptions) -> Result<Value, ShellError> {
    let parser = Parser::new_from_str(yaml.item);
    let ctx = &mut ParseCtx {
        parser,
        parser_span: span,
        yaml_span: yaml.span,
        anchors: HashMap::new(),
        spec: options.spec.unwrap_or_default(),
        options: &options,
    };

    let start = ctx.next_event()?;
    match start {
        Event::StreamStart { .. } => (),
        event => return Err(ctx.unexpected_event(event).into()),
    }

    let mut documents = Vec::new();
    loop {
        match ctx.next_event()? {
            Event::DocumentStart { version, .. } => documents.push(parse_document(ctx, version)?),
            Event::StreamEnd { .. } => break,
            Event::Comment { .. } => continue,
            event => return Err(ctx.unexpected_event(event).into()),
        }
    }

    use ParseMultiple as PM;
    let value = match (ctx.options.multiple, documents.len()) {
        (PM::Auto | PM::ForceSingle, 0) => Value::nothing(ctx.parser_span),
        (PM::Auto | PM::ForceSingle, 1) => documents.into_iter().next().expect("non-empty"),
        (PM::Auto | PM::ForceList, _) => Value::list(documents, ctx.parser_span),
        (PM::ForceSingle, _) => {
            return Err(ShellError::from(ParseError::TooManyDocuments {
                span: ctx.yaml_span,
            }));
        }
    };

    Ok(value)
}

struct ParseCtx<'i> {
    parser: Parser<'i, StrInput<'i>>,
    parser_span: Span,
    yaml_span: Span,
    anchors: HashMap<NonZeroUsize, Value>,
    spec: Spec,
    options: &'i ParseOptions,
}

impl<'i> ParseCtx<'i> {
    #[track_caller]
    fn next_event(&mut self) -> Result<Event<'i>, ParseError<'i>> {
        match self.parser.next_event() {
            None => Err(ParseError::Internal {
                error: InternalParserError::UnexpectedEventEnd {
                    location: Location::caller(),
                },
                span: self.parser_span,
            }),
            Some(Err(err)) => Err(ParseError::Scan {
                source: err,
                span: self.yaml_span,
            }),
            Some(Ok((event, _))) => Ok(event),
        }
    }

    #[track_caller]
    fn unexpected_event(&self, event: Event<'i>) -> ParseError<'i> {
        ParseError::Internal {
            error: InternalParserError::UnexpectedEvent {
                event,
                location: Location::caller(),
            },
            span: self.parser_span,
        }
    }

    fn unknown_tag_err(&self, err: UnknownTagError) -> ParseError<'i> {
        ParseError::UnknownTag {
            tag: err.0,
            span: self.yaml_span,
        }
    }

    #[track_caller]
    fn alias(&self, id: usize) -> Result<NonZeroUsize, ParseError<'i>> {
        NonZeroUsize::new(id).ok_or(ParseError::Internal {
            error: InternalParserError::ZeroAliasID {
                location: Location::caller(),
            },
            span: self.parser_span,
        })
    }

    fn set_anchor(&mut self, anchor_id: NonZeroUsize, value: Value) {
        self.anchors.insert(anchor_id, value);
    }

    fn maybe_set_anchor(&mut self, anchor_id: usize, value: &Value) {
        if let Some(anchor_id) = NonZeroUsize::new(anchor_id) {
            self.set_anchor(anchor_id, value.clone())
        }
    }

    #[track_caller]
    fn get_anchor(&self, anchor_id: NonZeroUsize) -> Result<Value, ShellError> {
        match self.anchors.get(&anchor_id) {
            Some(value) => Ok(value.clone()),
            None => Err(ShellError::from(ParseError::Internal {
                error: InternalParserError::MissingAlias {
                    location: Location::caller(),
                },
                span: self.parser_span,
            })),
        }
    }

    fn resolve_tag(&self, tag: Option<&Tag>) -> Result<Option<KnownTag>, ParseError<'i>> {
        if self.options.ignore_tags {
            return Ok(None);
        }

        tag.map(|tag| KnownTag::from_str(tag.to_string().as_str()))
            .transpose()
            .map_err(|err| self.unknown_tag_err(err))
    }
}

fn parse_document<'i>(
    ctx: &mut ParseCtx<'i>,
    version: Option<YamlVersion>,
) -> Result<Value, ShellError> {
    // An explicit spec wins. Otherwise a `%YAML` directive picks the spec for its document.
    // `granit-parser` already rejects major versions other than 1. A later 1.x minor is read as
    // 1.2 (YAML 1.2 §6.8.1), and 1.0 as 1.1.
    ctx.spec = match (ctx.options.spec, version) {
        (Some(spec), _) => spec,
        (None, None) => Spec::default(),
        (None, Some(YamlVersion { minor: 0 | 1, .. })) => Spec::V1_1,
        (None, Some(_)) => Spec::V1_2,
    };

    // Anchors are scoped to a single document, not the whole YAML stream.
    ctx.anchors.clear();

    let value = loop {
        match ctx.next_event()? {
            Event::Comment { .. } => continue,
            Event::Alias { anchor_id, .. } => break ctx.get_anchor(ctx.alias(anchor_id)?)?,
            Event::Scalar {
                value,
                style: scalar_style,
                anchor_id,
                tag,
                ..
            } => {
                let value = parse_scalar(ctx, value, scalar_style, tag)?;
                ctx.maybe_set_anchor(anchor_id, &value);
                break value;
            }
            Event::SequenceStart {
                style: structure_style,
                anchor_id,
                tag,
                ..
            } => {
                let value = parse_sequence(ctx, structure_style, tag)?;
                ctx.maybe_set_anchor(anchor_id, &value);
                break value;
            }
            Event::MappingStart {
                style: structure_style,
                anchor_id,
                tag,
                ..
            } => {
                let value = parse_mapping(ctx, structure_style, tag)?;
                ctx.maybe_set_anchor(anchor_id, &value);
                break value;
            }
            event => return Err(ctx.unexpected_event(event).into()),
        }
    };

    loop {
        match ctx.next_event()? {
            Event::Comment { .. } => continue,
            Event::DocumentEnd { .. } => return Ok(value),
            event => return Err(ctx.unexpected_event(event).into()),
        }
    }
}

fn parse_scalar<'i>(
    ctx: &mut ParseCtx<'i>,
    value: Cow<'i, str>,
    scalar_style: ScalarStyle,
    tag: Option<Cow<'i, Tag>>,
) -> Result<Value, ShellError> {
    let tag = ctx.resolve_tag(tag.as_deref())?;
    let value = value.as_ref();

    match tag {
        None => parse_scalar_untagged(ctx, value, scalar_style),
        Some(tag) => parse_scalar_tagged(ctx, value, tag),
    }
}

fn parse_scalar_untagged<'i>(
    ctx: &mut ParseCtx<'i>,
    value: &str,
    scalar_style: ScalarStyle,
) -> Result<Value, ShellError> {
    let span = ctx.parser_span;

    // Without tags, quoted and block scalars (every style but plain) can only be strings.
    if !matches!(scalar_style, ScalarStyle::Plain { .. }) {
        return Ok(Value::string(value, span));
    }

    use Spec::{V1_1, V1_2};
    #[deny(non_snake_case, reason = "ensure we don't suddenly wildcard match")]
    Ok(match (ctx.spec, value) {
        (_, s) if let Some(()) = v1_x::maybe_parse_null(ctx, s) => Value::nothing(span),
        (V1_1, s) if let Some(b) = v1_1::maybe_parse_bool(ctx, s) => Value::bool(b, span),
        (V1_2, s) if let Some(b) = v1_2::maybe_parse_bool(ctx, s) => Value::bool(b, span),
        (V1_1, s) if let Some(i) = v1_1::maybe_parse_int(ctx, s)? => Value::int(i, span),
        (V1_2, s) if let Some(i) = v1_2::maybe_parse_int(ctx, s)? => Value::int(i, span),
        (V1_1, s) if let Some(f) = v1_1::maybe_parse_float(ctx, s)? => Value::float(f, span),
        (V1_2, s) if let Some(f) = v1_2::maybe_parse_float(ctx, s)? => Value::float(f, span),
        (V1_1, s) if let Some(ts) = v1_x::maybe_parse_timestamp(ctx, s)? => Value::date(ts, span),
        (_, s) => Value::string(s, span),
    })
}

fn parse_scalar_tagged<'i>(
    ctx: &mut ParseCtx<'i>,
    value: &str,
    tag: KnownTag,
) -> Result<Value, ShellError> {
    use Spec::{V1_1, V1_2};
    #[deny(non_snake_case, reason = "ensure we don't suddenly wildcard match")]
    Ok(match (tag, ctx.spec) {
        (KnownTag::Str, _) => Value::string(value, ctx.parser_span),
        (KnownTag::Null, _) => v1_x::maybe_parse_null(ctx, value)
            .map(|()| Value::nothing(ctx.parser_span))
            .ok_or_else(|| ParseError::Null {
                attempted: value.to_owned(),
                span: ctx.yaml_span,
            })?,
        (KnownTag::Bool, V1_1) => v1_1::maybe_parse_bool(ctx, value)
            .map(|bool| Value::bool(bool, ctx.parser_span))
            .ok_or_else(|| ParseError::Bool {
                attempted: value.to_owned(),
                span: ctx.yaml_span,
            })?,
        (KnownTag::Bool, V1_2) => v1_2::maybe_parse_bool(ctx, value)
            .map(|bool| Value::bool(bool, ctx.parser_span))
            .ok_or_else(|| ParseError::Bool {
                attempted: value.to_owned(),
                span: ctx.yaml_span,
            })?,
        (KnownTag::Int, V1_1) => v1_1::maybe_parse_int(ctx, value)?
            .map(|int| Value::int(int, ctx.parser_span))
            .ok_or_else(|| ParseError::Int {
                attempted: value.to_owned(),
                base_and_err: None,
                span: ctx.yaml_span,
            })?,
        (KnownTag::Int, V1_2) => v1_2::maybe_parse_int(ctx, value)?
            .map(|int| Value::int(int, ctx.parser_span))
            .ok_or_else(|| ParseError::Int {
                attempted: value.to_owned(),
                base_and_err: None,
                span: ctx.yaml_span,
            })?,
        (KnownTag::Float, V1_1) => v1_1::maybe_parse_float(ctx, value)?
            .map(|float| Value::float(float, ctx.parser_span))
            .ok_or_else(|| ParseError::Float {
                attempted: value.to_owned(),
                base_and_err: None,
                span: ctx.yaml_span,
            })?,
        (KnownTag::Float, V1_2) => v1_2::maybe_parse_float(ctx, value)?
            .map(|float| Value::float(float, ctx.parser_span))
            .ok_or_else(|| ParseError::Float {
                attempted: value.to_owned(),
                base_and_err: None,
                span: ctx.yaml_span,
            })?,
        (KnownTag::Binary, _) => Value::binary(
            BASE64_STANDARD
                .decode(
                    // for the base64 value, we need to filter out any whitespace
                    value
                        .chars()
                        .filter(|c| !c.is_whitespace())
                        .collect::<String>(),
                )
                .map_err(|err| ParseError::Binary {
                    attempted: value.to_owned(),
                    err,
                    span: ctx.yaml_span,
                })?,
            ctx.parser_span,
        ),
        (KnownTag::Glob, _) => Value::glob(value, false, ctx.parser_span),
        (KnownTag::Filesize, V1_1) => v1_1::maybe_parse_int(ctx, value)?
            .map(|int| Value::filesize(int, ctx.parser_span))
            .ok_or_else(|| ParseError::Int {
                attempted: value.to_owned(),
                base_and_err: None,
                span: ctx.yaml_span,
            })?,
        (KnownTag::Filesize, V1_2) => v1_2::maybe_parse_int(ctx, value)?
            .map(|int| Value::filesize(int, ctx.parser_span))
            .ok_or_else(|| ParseError::Int {
                attempted: value.to_owned(),
                base_and_err: None,
                span: ctx.yaml_span,
            })?,
        (KnownTag::Duration, V1_1) => v1_1::maybe_parse_int(ctx, value)?
            .map(|int| Value::duration(int, ctx.parser_span))
            .ok_or_else(|| ParseError::Int {
                attempted: value.to_owned(),
                base_and_err: None,
                span: ctx.yaml_span,
            })?,
        (KnownTag::Duration, V1_2) => v1_2::maybe_parse_int(ctx, value)?
            .map(|int| Value::duration(int, ctx.parser_span))
            .ok_or_else(|| ParseError::Int {
                attempted: value.to_owned(),
                base_and_err: None,
                span: ctx.yaml_span,
            })?,
        (KnownTag::Timestamp, _) => v1_x::maybe_parse_timestamp(ctx, value)?
            .map(|ts| Value::date(ts, ctx.parser_span))
            .ok_or_else(|| ParseError::Timestamp {
                attempted: value.to_owned(),
                issue: None,
                span: ctx.yaml_span,
            })?,
        (KnownTag::Range, _) => {
            let mut range = Value::range(
                Range::from_str(value).map_err(|err| ParseError::Range {
                    attempted: value.to_owned(),
                    err,
                    span: ctx.yaml_span,
                })?,
                ctx.parser_span,
            );
            // Given here, not to the parsed value afterwards: an alias shares the value of its
            // anchor, and walking the whole value would copy every alias out.
            if let Some(signals) = &ctx.options.signals {
                range.inject_signals_recursive(signals);
            }
            range
        }
        (KnownTag::CellPath, _) => Value::cell_path(
            CellPath::from_str(value)
                .map(|cp| cp.with_fallback_span(ctx.parser_span))
                .map_err(|err| ParseError::CellPath {
                    attempted: value.to_owned(),
                    err,
                    span: ctx.yaml_span,
                })?,
            ctx.parser_span,
        ),

        // unimplemented tag
        (KnownTag::Closure | KnownTag::Error, _) => {
            return Err(ShellError::from(ParseError::UnimplementedTag {
                tag,
                span: ctx.yaml_span,
            }));
        }

        // incorrect tag
        (
            KnownTag::Map
            | KnownTag::Seq
            | KnownTag::OMap
            | KnownTag::Pairs
            | KnownTag::Set
            | KnownTag::Merge,
            _,
        ) => {
            return Err(ShellError::from(ParseError::IncorrectTag {
                tag,
                at: NodeKind::Scalar,
                span: ctx.yaml_span,
            }));
        }

        // unsupported tag
        (KnownTag::Value | KnownTag::Yaml, _) => {
            return Err(ShellError::from(ParseError::UnsupportedTag {
                tag,
                at: NodeKind::Scalar,
                span: ctx.yaml_span,
            }));
        }
    })
}

fn parse_sequence<'i>(
    ctx: &mut ParseCtx<'i>,
    _structure_style: StructureStyle,
    tag: Option<Cow<'i, Tag>>,
) -> Result<Value, ShellError> {
    let tag = ctx.resolve_tag(tag.as_deref())?;

    let mut values = Vec::new();
    loop {
        match ctx.next_event()? {
            Event::Comment { .. } => continue,
            Event::Alias { anchor_id, .. } => values.push(ctx.get_anchor(ctx.alias(anchor_id)?)?),
            Event::Scalar {
                value,
                style: scalar_style,
                anchor_id,
                tag,
                ..
            } => {
                let value = parse_scalar(ctx, value, scalar_style, tag)?;
                ctx.maybe_set_anchor(anchor_id, &value);
                values.push(value);
            }
            Event::SequenceStart {
                style: structure_style,
                anchor_id,
                tag,
                ..
            } => {
                let value = parse_sequence(ctx, structure_style, tag)?;
                ctx.maybe_set_anchor(anchor_id, &value);
                values.push(value);
            }
            Event::MappingStart {
                style: structure_style,
                anchor_id,
                tag,
                ..
            } => {
                let value = parse_mapping(ctx, structure_style, tag)?;
                ctx.maybe_set_anchor(anchor_id, &value);
                values.push(value);
            }
            Event::SequenceEnd { .. } => break,
            event => return Err(ctx.unexpected_event(event).into()),
        }
    }

    let tag = tag.unwrap_or(KnownTag::Seq);
    match tag {
        KnownTag::Seq => Ok(Value::list(values, ctx.parser_span)),
        KnownTag::Pairs => {
            let mut pairs = Vec::with_capacity(values.len());
            for value in values.into_iter() {
                let span = value.span();
                let ty = value.get_type();
                let record = value
                    .into_record()
                    .map_err(|_| ParseError::PairsNotARecord {
                        found: ty,
                        span: ctx.yaml_span,
                    })?;
                let mut iter = record.into_iter();
                pairs.push(match (iter.next(), iter.next()) {
                    (None, None) => Err(ParseError::PairsEmpty {
                        span: ctx.yaml_span,
                    }),
                    (Some((key, value)), None) => Ok(Value::record(
                        record!(
                            "key" => Value::string(key, span),
                            "value" => value
                        ),
                        span,
                    )),
                    (_, Some(_)) => Err(ParseError::PairsTooMany {
                        span: ctx.yaml_span,
                    }),
                }?);
            }
            Ok(Value::list(pairs, ctx.parser_span))
        }
        KnownTag::OMap => {
            let mut entries = Vec::with_capacity(values.len());
            let mut keys = HashSet::with_capacity(values.len());
            for value in values.into_iter() {
                let ty = value.get_type();
                let record = value
                    .into_record()
                    .map_err(|_| ParseError::OMapNotARecord {
                        found: ty,
                        span: ctx.yaml_span,
                    })?;
                let mut iter = record.into_iter();
                match (iter.next(), iter.next()) {
                    (None, None) => {
                        return Err(ShellError::from(ParseError::OMapEmpty {
                            span: ctx.yaml_span,
                        }));
                    }
                    (Some((key, value)), None) => {
                        if !keys.insert(key.clone()) {
                            return Err(ShellError::from(ParseError::OMapDuplicateKey {
                                duplicate: key.clone(),
                                span: ctx.yaml_span,
                            }));
                        }

                        entries.push((key, value))
                    }
                    (_, Some(_)) => {
                        return Err(ShellError::from(ParseError::OMapTooMany {
                            span: ctx.yaml_span,
                        }));
                    }
                }
            }
            Ok(Value::record(Record::from_iter(entries), ctx.parser_span))
        }

        // incorrect tag
        KnownTag::Map
        | KnownTag::Str
        | KnownTag::Null
        | KnownTag::Bool
        | KnownTag::Int
        | KnownTag::Float
        | KnownTag::Binary
        | KnownTag::Set
        | KnownTag::Merge
        | KnownTag::Glob
        | KnownTag::Filesize
        | KnownTag::Duration
        | KnownTag::Range
        | KnownTag::Closure
        | KnownTag::Error
        | KnownTag::Timestamp
        | KnownTag::CellPath => Err(ShellError::from(ParseError::IncorrectTag {
            tag,
            at: NodeKind::Sequence,
            span: ctx.yaml_span,
        })),

        // unsupported tag
        KnownTag::Value | KnownTag::Yaml => Err(ShellError::from(ParseError::UnsupportedTag {
            tag,
            at: NodeKind::Sequence,
            span: ctx.parser_span,
        })),
    }
}

fn parse_mapping<'i>(
    ctx: &mut ParseCtx<'i>,
    _structure_style: StructureStyle,
    tag: Option<Cow<'i, Tag>>,
) -> Result<Value, ShellError> {
    let tag = ctx.resolve_tag(tag.as_deref())?;

    let mut values = Vec::new();
    let mut keys = HashSet::new();

    let mut merge = Record::new();
    let merge_strategy = MergeStrategy::Shallow;

    let record = 'record: loop {
        let key = 'key: loop {
            // expect a key or end
            match ctx.next_event()? {
                Event::Comment { .. } => continue,
                Event::Scalar {
                    value,
                    style: scalar_style,
                    anchor_id,
                    tag,
                    ..
                } => {
                    let value = parse_key(ctx, value, scalar_style, tag)?;
                    if anchor_id != 0 {
                        return Err(ShellError::from(ParseError::UnsupportedKeyAnchor {
                            span: ctx.yaml_span,
                        }));
                    }
                    break 'key value;
                }
                Event::MappingEnd { .. } => {
                    let record = Record::from_iter(values);
                    // Without `<<` there is nothing to merge into, and the keys are already
                    // unique, so merging into the empty record would only copy it key by key.
                    break 'record match merge.is_empty() {
                        true => record,
                        false => merge.merge(record, merge_strategy, ctx.parser_span)?,
                    };
                }
                Event::MappingStart { .. } => {
                    return Err(ShellError::from(ParseError::UnsupportedKey {
                        attempted: None,
                        ty: Type::record(),
                        span: ctx.parser_span,
                    }));
                }
                Event::SequenceStart { .. } => {
                    return Err(ShellError::from(ParseError::UnsupportedKey {
                        attempted: None,
                        ty: Type::list(Type::Any),
                        span: ctx.parser_span,
                    }));
                }
                event => return Err(ctx.unexpected_event(event).into()),
            }
        };

        let value = 'value: loop {
            // expect a value
            match ctx.next_event()? {
                Event::Comment { .. } => continue,
                Event::Alias { anchor_id, .. } => {
                    break 'value ctx.get_anchor(ctx.alias(anchor_id)?)?;
                }
                Event::Scalar {
                    value,
                    style: scalar_style,
                    anchor_id,
                    tag,
                    ..
                } => {
                    let value = parse_scalar(ctx, value, scalar_style, tag)?;
                    ctx.maybe_set_anchor(anchor_id, &value);
                    break 'value value;
                }
                Event::SequenceStart {
                    style: structure_style,
                    anchor_id,
                    tag,
                    ..
                } => {
                    let value = parse_sequence(ctx, structure_style, tag)?;
                    ctx.maybe_set_anchor(anchor_id, &value);
                    break 'value value;
                }
                Event::MappingStart {
                    style: structure_style,
                    anchor_id,
                    tag,
                    ..
                } => {
                    let value = parse_mapping(ctx, structure_style, tag)?;
                    ctx.maybe_set_anchor(anchor_id, &value);
                    break 'value value;
                }
                event => return Err(ctx.unexpected_event(event).into()),
            }
        };

        match key {
            MapKey::Merge => match value {
                Value::Record { val, .. } => {
                    merge = merge.merge(val.into_owned(), merge_strategy, ctx.parser_span)?;
                }
                Value::List { vals, .. } => {
                    for val in vals.into_iter().rev() {
                        let Value::Record { val, .. } = val else {
                            return Err(ShellError::from(ParseError::InvalidMergeList {
                                found: val.get_type(),
                                span: ctx.yaml_span,
                            }));
                        };

                        merge = merge.merge(val.into_owned(), merge_strategy, ctx.parser_span)?;
                    }
                }
                v => {
                    return Err(ShellError::from(ParseError::InvalidMergeType {
                        found: v.get_type(),
                        span: ctx.yaml_span,
                    }));
                }
            },

            MapKey::Normal(key) => {
                if !keys.insert(key.clone()) {
                    return Err(ShellError::from(ParseError::DuplicateKey {
                        duplicate: key,
                        span: ctx.yaml_span,
                    }));
                }

                values.push((key, value));
            }
        }
    };

    let tag = tag.unwrap_or(KnownTag::Map);
    match tag {
        KnownTag::Map => Ok(Value::record(record, ctx.parser_span)),
        KnownTag::Set => {
            let mut values = Vec::with_capacity(record.len());
            for (key, value) in record {
                match value {
                    // in a set every values has to be a null value
                    Value::Nothing { .. } => (),
                    v => {
                        return Err(ShellError::from(ParseError::SetFoundNotNull {
                            found: v.get_type(),
                            span: ctx.yaml_span,
                        }));
                    }
                }

                // technically in a set we could represent complexer values than strings but this is
                // too much work for that niche of an application
                values.push(Value::string(key, value.span()));
            }
            Ok(Value::list(values, ctx.parser_span))
        }

        // incorrect tag
        KnownTag::Seq
        | KnownTag::Str
        | KnownTag::Null
        | KnownTag::Bool
        | KnownTag::Int
        | KnownTag::Float
        | KnownTag::Binary
        | KnownTag::OMap
        | KnownTag::Pairs
        | KnownTag::Merge
        | KnownTag::Glob
        | KnownTag::Filesize
        | KnownTag::Duration
        | KnownTag::Range
        | KnownTag::Closure
        | KnownTag::Error
        | KnownTag::Timestamp
        | KnownTag::CellPath => Err(ShellError::from(ParseError::IncorrectTag {
            tag,
            at: NodeKind::Mapping,
            span: ctx.yaml_span,
        })),

        // unsupported tag
        KnownTag::Value | KnownTag::Yaml => Err(ShellError::from(ParseError::UnsupportedTag {
            tag,
            at: NodeKind::Mapping,
            span: ctx.parser_span,
        })),
    }
}

enum MapKey {
    Normal(String),
    Merge,
}

fn parse_key<'i>(
    ctx: &mut ParseCtx<'i>,
    value: Cow<'i, str>,
    scalar_style: ScalarStyle,
    tag: Option<Cow<'i, Tag>>,
) -> Result<MapKey, ShellError> {
    let tag = ctx.resolve_tag(tag.as_deref())?;
    match tag {
        None => match (value.as_ref(), scalar_style, ctx.options.key_resolution) {
            ("<<", ScalarStyle::Plain { .. }, _) => Ok(MapKey::Merge),
            (_, ScalarStyle::Plain { .. }, KeyResolution::Strict) => {
                match parse_scalar_untagged(ctx, value.as_ref(), scalar_style)? {
                    Value::String { val, .. } => Ok(MapKey::Normal(val)),
                    v => Err(ShellError::from(ParseError::UnsupportedKey {
                        attempted: Some(value.to_string()),
                        ty: v.get_type(),
                        span: ctx.parser_span,
                    })),
                }
            }
            _ => Ok(MapKey::Normal(value.to_string())),
        },
        Some(tag) => match tag {
            KnownTag::Str => Ok(MapKey::Normal(value.to_string())),
            KnownTag::Merge => Ok(MapKey::Merge),

            // According to spec a key node may be just about everything:
            // https://yaml.org/spec/1.2.2/#mapping
            // However nushell is only able to represent mappings via `Record`,
            // therefore we enforce keys as strings.
            _ => Err(ShellError::from(ParseError::UnsupportedTag {
                tag,
                at: NodeKind::Key,
                span: ctx.parser_span,
            })),
        },
    }
}

macro_rules! parse_int {
    ($re:literal, $base:literal, $spec:literal) => {
        pastey::paste! {
            static [<INT_BASE $base>]: ::std::sync::LazyLock<::regex::Regex> =
                ::std::sync::LazyLock::new(|| ::regex::Regex::new($re)
                    .expect(concat!("valid int base ", $base, " regex for spec v", $spec)
            ));

            #[allow(clippy::from_str_radix_10, reason = "we do want to invoke this also with 10")]
            fn [<parse_int_base $base>]<'i>(
                ctx: &mut crate::yaml::parse::ParseCtx<'i>,
                input: &str,
                caps: ::regex::Captures<'_>
            ) -> Result<i64, crate::yaml::error::ParseError<'i>> {
                let negative = caps.name("sign").is_some_and(|m| m.as_str() == "-");

                // Parse the sign with the digits: the digits of `i64::MIN` alone overflow `i64`.
                let digits = &caps["digits"];
                let digits = match (negative, digits.contains("_")) {
                    (false, false) => ::std::borrow::Cow::Borrowed(digits),
                    (false, true) => ::std::borrow::Cow::Owned(digits.replace("_", "")),
                    (true, _) => ::std::borrow::Cow::Owned(format!("-{}", digits.replace("_", ""))),
                };

                i64::from_str_radix(&digits, $base)
                    .map_err(|err| crate::yaml::error::ParseError::Int {
                        attempted: input.to_owned(),
                        base_and_err: Some(($base, err)),
                        span: ctx.yaml_span,
                    })
            }
        }
    };
}

// same for v1.1 and v1.2
mod v1_x {
    use super::*;

    pub static INFINITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[-+]?\.(inf|Inf|INF)$").expect("valid infinity regex for spec v1.x")
    });

    pub static NAN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\.(nan|NaN|NAN)$").expect("valid NaN regex for spec v1.x"));

    /// Whether `input` could be an int, float or timestamp. Every pattern for those in both specs
    /// is anchored at the start and begins with a sign, a digit or a dot, so a scalar starting
    /// with anything else (most strings and keys) skips the regexes.
    pub fn may_be_number(input: &str) -> bool {
        matches!(
            input.as_bytes().first(),
            Some(b'0'..=b'9' | b'+' | b'-' | b'.')
        )
    }

    pub fn maybe_parse_null<'i>(_: &mut ParseCtx<'i>, input: &str) -> Option<()> {
        match input {
            "null" | "Null" | "NULL" | "~" | "" => Some(()),
            _ => None,
        }
    }

    pub static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
        // this regex is slightly modified from the spec to actually accept the examples
        // provided in the spec
        // https://yaml.org/type/timestamp
        Regex::new(concat!(
            "^(",                                                           // beginning
            "(?<y>[0-9][0-9][0-9][0-9])-(?<m>[0-9][0-9])-(?<d>[0-9][0-9])", // ymd
            "|(?<year>[0-9][0-9][0-9][0-9])",                               // year
            "-(?<month>[0-9][0-9]?)",                                       // month
            "-(?<day>[0-9][0-9]?)",                                         // day
            "([Tt]|[ \t]+)(?<hour>[0-9][0-9]?)",                            // hour
            ":(?<minute>[0-9][0-9])",                                       // minute
            ":(?<second>[0-9][0-9])",                                       // second
            r"(?<fraction>\.[0-9]*)?",                                      // fraction
            "([ \t]*(?:Z|(?<tz_sign>[-+])(?<tz_hour>[0-9][0-9]?)(?::(?<tz_minute>[0-9][0-9]))?))?", // time zone
            ")$", // end
        ))
        .expect("valid timestamp regex for spec v1.x")
    });
    fn parse_timestamp<'i>(
        ctx: &mut ParseCtx<'i>,
        input: &str,
        caps: Captures<'_>,
    ) -> Result<DateTime, ParseError<'i>> {
        let issue = |issue| ParseError::Timestamp {
            attempted: input.to_owned(),
            issue: Some(issue),
            span: ctx.yaml_span,
        };
        let year = caps
            .name("y")
            .or(caps.name("year"))
            .expect("year exists in either capture")
            .as_str()
            .parse()
            .expect("valid year, only 4 digits");
        let month = caps
            .name("m")
            .or(caps.name("month"))
            .expect("month exists in either capture")
            .as_str()
            .parse()
            .expect("valid month, only 2 digits");
        let day = caps
            .name("d")
            .or(caps.name("day"))
            .expect("day exists in either capture")
            .as_str()
            .parse()
            .expect("valid day, only 2 digits");
        let date =
            civil::Date::new(year, month, day).map_err(|_| issue(TimestampIssue::InvalidDate))?;

        let (Some(hour), Some(minute), Some(second)) =
            (caps.name("hour"), caps.name("minute"), caps.name("second"))
        else {
            // the TIMESTAMP regex guarantees hour, minute, and second are all present or all absent
            return DateTime::from_civil(date.to_datetime(civil::Time::midnight()), Offset::UTC)
                .ok_or_else(|| issue(TimestampIssue::InvalidDate));
        };

        let hour = hour
            .as_str()
            .parse()
            .expect("valid hour, only 1 or two digits");
        let minute = minute
            .as_str()
            .parse()
            .expect("valid minute, only 1 or two digits");
        let second: i8 = second
            .as_str()
            .parse()
            .expect("valid second, only 1 or 2 digits");

        let nano = match caps.name("fraction") {
            None => 0,
            // The regex allows a trailing dot with no digits, which is not a valid float.
            Some(fraction) if fraction.as_str() == "." => 0,
            Some(fraction) => {
                let fraction = f64::from_str(fraction.as_str())
                    .map_err(|_| issue(TimestampIssue::InvalidTime))?;
                Duration::from_secs_f64(fraction).subsec_nanos() as i32
            }
        };
        // A leap second, second 60, reads as second 59, as nushell's other date readers do.
        let second = if second == 60 { 59 } else { second };
        let time = civil::Time::new(hour, minute, second, nano)
            .map_err(|_| issue(TimestampIssue::InvalidTime))?;

        let datetime = date.to_datetime(time);
        let Some(tz_hour) = caps.name("tz_hour") else {
            return DateTime::from_civil(datetime, Offset::UTC)
                .ok_or_else(|| issue(TimestampIssue::InvalidDate));
        };

        let mut offset = Duration::from_hours(
            tz_hour
                .as_str()
                .parse()
                .expect("valid hour, only 1 or 2 digits"),
        );
        if let Some(tz_minute) = caps.name("tz_minute") {
            offset += Duration::from_mins(
                tz_minute
                    .as_str()
                    .parse()
                    .expect("valid minute, only 2 digits"),
            );
        }
        let seconds = offset.as_secs() as i32;
        let seconds = match caps.name("tz_sign").map(|m| m.as_str()) {
            None | Some("+") => seconds,
            Some("-") => -seconds,
            _ => unreachable!("regex only matches '+' or '-'"),
        };
        // An offset of a day or more is invalid, as it always has been.
        let offset = (seconds.unsigned_abs() < 86_400)
            .then(|| Offset::from_seconds(seconds).ok())
            .flatten()
            .ok_or_else(|| issue(TimestampIssue::InvalidOffset))?;

        DateTime::from_civil(datetime, offset).ok_or_else(|| issue(TimestampIssue::InvalidDate))
    }

    // this is placed in v1_x as we use it for 1.2 parsing too, but not implicitly
    pub fn maybe_parse_timestamp<'i>(
        ctx: &mut ParseCtx<'i>,
        input: &str,
    ) -> Result<Option<DateTime>, ParseError<'i>> {
        if !may_be_number(input) {
            return Ok(None);
        }
        if let Some(caps) = TIMESTAMP.captures(input) {
            return parse_timestamp(ctx, input, caps).map(Some);
        }

        Ok(None)
    }

    /// Inputs around the edges of the number patterns, for the tests of the shortcuts that skip
    /// them ([`may_be_number`] and `v1_2::plain_decimal`).
    #[cfg(test)]
    pub const NUMBER_EDGES: &[&str] = &[
        "",
        " 1",
        "\t1",
        "1 ",
        "a1",
        "_1",
        "~1",
        "(1)",
        "e5",
        "E5",
        "x1",
        "inf",
        "nan",
        "Inf",
        "0",
        "00",
        "007",
        "-0",
        "+0",
        "-",
        "+",
        ".",
        "..",
        "-.",
        "+.",
        "1.",
        ".5",
        "-.5",
        "1e5",
        "1e+5",
        "1.0e-5",
        "1_000",
        "+1_0",
        "1_0.5",
        "0b101",
        "-0b11",
        "0o17",
        "-0o17",
        "017",
        "0x1F",
        "-0x1f",
        "0x",
        "0o",
        "0b",
        ".inf",
        "-.Inf",
        "+.INF",
        ".nan",
        ".NaN",
        "+.nan",
        "1:2",
        "190:20:30",
        "-1:30",
        "190:20:30.15",
        "2002-12-14",
        "2001-12-14t21:59:43.10-05:00",
        "9223372036854775807",
        "9223372036854775808",
        "-9223372036854775808",
        "1 2",
        "12abc",
        "\u{661}\u{662}",
        "\u{2212}12",
        "\u{ff11}\u{ff12}",
        "12\n",
        "--5",
        "+-5",
        "-+5",
    ];

    #[cfg(test)]
    #[test]
    fn may_be_number_only_skips_what_no_pattern_matches() {
        let patterns: [&Regex; 3] = [&INFINITY, &NAN, &TIMESTAMP];
        for input in NUMBER_EDGES {
            if !may_be_number(input) {
                for re in patterns {
                    assert!(!re.is_match(input), "{re} matches {input:?}");
                }
            }
        }
    }

    #[cfg(test)]
    #[rstest::rstest]
    #[case::infinity(&INFINITY)]
    #[case::nan(&NAN)]
    #[case::timestamp(&TIMESTAMP)]
    fn regex_valid(#[case] re: &LazyLock<Regex>) {
        LazyLock::force(re);
    }
}

mod v1_1 {
    use super::*;

    parse_int!("^(?<sign>[-+]?)0b(?<digits>[0-1_]+)$", 2, "1.1");
    parse_int!("^(?<sign>[-+]?)0(?<digits>[0-7_]+)$", 8, "1.1");
    parse_int!("^(?<sign>[-+]?)(?<digits>0|[1-9][0-9_]*)$", 10, "1.1");
    parse_int!("^(?<sign>[-+]?)0x(?<digits>[0-9a-fA-F_]+)$", 16, "1.1");

    static INT_BASE60: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("^(?<sign>[-+]?)(?<digits>[1-9][0-9_]*(:[0-5]?[0-9])+)$")
            .expect("valid int base 60 regex for spec v1.1")
    });
    fn parse_int_base60<'i>(
        ctx: &mut ParseCtx<'i>,
        input: &str,
        caps: Captures<'_>,
    ) -> Result<i64, ParseError<'i>> {
        let sign = match caps.name("sign").map(|m| m.as_str()).unwrap_or_default() {
            "+" | "" => 1,
            "-" => -1,
            _ => unreachable!(r#"regex only matches "+", "-" or "" here"#),
        };

        let mut sum = 0;
        let split: Vec<_> = caps["digits"].split(":").collect();
        for (pow, digits) in split.into_iter().rev().enumerate() {
            let digits = match digits.contains("_") {
                true => Cow::Owned(digits.replace("_", "")),
                false => Cow::Borrowed(digits),
            };

            let int = i64::from_str(&digits).map_err(|err| ParseError::Int {
                attempted: input.to_owned(),
                base_and_err: Some((60, err)),
                span: ctx.yaml_span,
            })?;
            sum += 60i64.pow(pow as u32) * int;
        }

        Ok(sum * sign)
    }

    pub fn maybe_parse_int<'i>(
        ctx: &mut ParseCtx<'i>,
        input: &str,
    ) -> Result<Option<i64>, ParseError<'i>> {
        if !v1_x::may_be_number(input) {
            return Ok(None);
        }
        Ok(Some(match input {
            s if let Some(caps) = INT_BASE2.captures(s) => parse_int_base2(ctx, s, caps)?,
            s if let Some(caps) = INT_BASE8.captures(s) => parse_int_base8(ctx, input, caps)?,
            s if let Some(caps) = INT_BASE10.captures(s) => parse_int_base10(ctx, input, caps)?,
            s if let Some(caps) = INT_BASE16.captures(s) => parse_int_base16(ctx, input, caps)?,
            s if let Some(caps) = INT_BASE60.captures(s) => parse_int_base60(ctx, input, caps)?,
            _ => return Ok(None),
        }))
    }

    static FLOAT_BASE10: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[-+]?([0-9][0-9_]*)?\.[0-9_]*([eE][-+][0-9]+)?$")
            .expect("valid float base 10 regex for spec v1.1")
    });
    fn parse_float_base10<'i>(ctx: &mut ParseCtx<'i>, input: &str) -> Result<f64, ParseError<'i>> {
        let no_underscore = match input.contains("_") {
            true => Cow::Owned(input.replace("_", "")),
            false => Cow::Borrowed(input),
        };

        f64::from_str(&no_underscore).map_err(|err| ParseError::Float {
            attempted: input.to_owned(),
            base_and_err: Some((10, err)),
            span: ctx.yaml_span,
        })
    }

    static FLOAT_BASE60: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?<sign>[-+]?)(?<digits>[0-9][0-9_]*(:[0-5]?[0-9])+\.[0-9_]*)$")
            .expect("valid float base 60 regex for spec v1.1")
    });
    fn parse_float_base60<'i>(
        ctx: &mut ParseCtx<'i>,
        input: &str,
        caps: Captures<'_>,
    ) -> Result<f64, ParseError<'i>> {
        let sign = match caps.name("sign").map(|m| m.as_str()).unwrap_or_default() {
            "+" | "" => 1.0,
            "-" => -1.0,
            _ => unreachable!(r#"regex only matches "+", "-" or "" here"#),
        };

        let mut sum = 0.0;
        let split: Vec<_> = caps["digits"].split(":").collect();
        for (pow, digits) in split.into_iter().rev().enumerate() {
            let digits = match digits.contains("_") {
                true => Cow::Owned(digits.replace("_", "")),
                false => Cow::Borrowed(digits),
            };

            let float = f64::from_str(&digits).map_err(|err| ParseError::Float {
                attempted: input.to_owned(),
                base_and_err: Some((10, err)),
                span: ctx.yaml_span,
            })?;
            sum += 60f64.powf(pow as f64) * float;
        }

        Ok(sum * sign)
    }

    pub fn maybe_parse_float<'i>(
        ctx: &mut ParseCtx<'i>,
        input: &str,
    ) -> Result<Option<f64>, ParseError<'i>> {
        if !v1_x::may_be_number(input) {
            return Ok(None);
        }
        Ok(Some(match input {
            s if FLOAT_BASE10.is_match(s) => parse_float_base10(ctx, s)?,
            s if let Some(caps) = FLOAT_BASE60.captures(s) => parse_float_base60(ctx, input, caps)?,
            s if v1_x::INFINITY.is_match(s) => match s.starts_with("-") {
                true => f64::NEG_INFINITY,
                false => f64::INFINITY,
            },
            s if v1_x::NAN.is_match(s) => f64::NAN,
            _ => return Ok(None),
        }))
    }

    pub fn maybe_parse_bool<'i>(_: &mut ParseCtx<'i>, input: &str) -> Option<bool> {
        Some(match input {
            "y" | "Y" | "yes" | "Yes" | "YES" => true,
            "n" | "N" | "no" | "No" | "NO" => false,
            "true" | "True" | "TRUE" => true,
            "false" | "False" | "FALSE" => false,
            "on" | "On" | "ON" => true,
            "off" | "Off" | "OFF" => false,
            _ => return None,
        })
    }

    #[cfg(test)]
    #[rstest::rstest]
    #[case::int_base2(&INT_BASE2)]
    #[case::int_base8(&INT_BASE8)]
    #[case::int_base10(&INT_BASE10)]
    #[case::int_base16(&INT_BASE16)]
    #[case::int_base60(&INT_BASE60)]
    #[case::float_base10(&FLOAT_BASE10)]
    #[case::float_base60(&FLOAT_BASE60)]
    fn regex_valid(#[case] re: &LazyLock<Regex>) {
        LazyLock::force(re);
    }

    #[cfg(test)]
    #[test]
    fn may_be_number_only_skips_what_no_pattern_matches() {
        let patterns: [&Regex; 7] = [
            &INT_BASE2,
            &INT_BASE8,
            &INT_BASE10,
            &INT_BASE16,
            &INT_BASE60,
            &FLOAT_BASE10,
            &FLOAT_BASE60,
        ];
        for input in v1_x::NUMBER_EDGES {
            if !v1_x::may_be_number(input) {
                for re in patterns {
                    assert!(!re.is_match(input), "{re} matches {input:?}");
                }
            }
        }
    }
}

mod v1_2 {
    use super::*;

    parse_int!("^(?<sign>[-+]?)(?<digits>[0-9]+)$", 10, "1.2");
    parse_int!("^0o(?<digits>[0-7]+)$", 8, "1.2");
    parse_int!("^0x(?<digits>[0-9a-fA-F]+)$", 16, "1.2");

    pub fn maybe_parse_int<'i>(
        ctx: &mut ParseCtx<'i>,
        input: &str,
    ) -> Result<Option<i64>, ParseError<'i>> {
        if !v1_x::may_be_number(input) {
            return Ok(None);
        }
        // Most ints are plain decimals: match `INT_BASE10` by hand and skip the capture regexes.
        // Nothing else here matches a sign and digits only, so trying it first is safe.
        if is_plain_decimal(input) {
            return input
                .parse::<i64>()
                .map(Some)
                .map_err(|err| ParseError::Int {
                    attempted: input.to_owned(),
                    base_and_err: Some((10, err)),
                    span: ctx.yaml_span,
                });
        }
        Ok(Some(match input {
            s if let Some(caps) = INT_BASE8.captures(s) => parse_int_base8(ctx, input, caps)?,
            s if let Some(caps) = INT_BASE10.captures(s) => parse_int_base10(ctx, input, caps)?,
            s if let Some(caps) = INT_BASE16.captures(s) => parse_int_base16(ctx, input, caps)?,
            _ => return Ok(None),
        }))
    }

    /// Whether `input` matches `INT_BASE10` (`[-+]?[0-9]+`), which `str::parse::<i64>` reads as is.
    fn is_plain_decimal(input: &str) -> bool {
        let digits = input.strip_prefix(['-', '+']).unwrap_or(input);
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
    }

    static FLOAT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?$")
            .expect("valid float regex for spec v1.2")
    });
    fn parse_float<'i>(ctx: &mut ParseCtx<'i>, input: &str) -> Result<f64, ParseError<'i>> {
        f64::from_str(input).map_err(|err| ParseError::Float {
            attempted: input.to_owned(),
            base_and_err: Some((10, err)),
            span: ctx.yaml_span,
        })
    }

    pub fn maybe_parse_float<'i>(
        ctx: &mut ParseCtx<'i>,
        input: &str,
    ) -> Result<Option<f64>, ParseError<'i>> {
        if !v1_x::may_be_number(input) {
            return Ok(None);
        }
        Ok(Some(match input {
            s if FLOAT.is_match(s) => parse_float(ctx, s)?,
            s if v1_x::INFINITY.is_match(s) => match s.starts_with("-") {
                true => f64::NEG_INFINITY,
                false => f64::INFINITY,
            },
            s if v1_x::NAN.is_match(s) => f64::NAN,
            _ => return Ok(None),
        }))
    }

    pub fn maybe_parse_bool<'i>(_: &mut ParseCtx<'i>, input: &str) -> Option<bool> {
        Some(match input {
            "true" | "True" | "TRUE" => true,
            "false" | "False" | "FALSE" => false,
            _ => return None,
        })
    }

    #[cfg(test)]
    #[rstest::rstest]
    #[case::int_base8(&INT_BASE8)]
    #[case::int_base10(&INT_BASE10)]
    #[case::int_base16(&INT_BASE16)]
    #[case::float(&FLOAT)]
    fn regex_valid(#[case] re: &LazyLock<Regex>) {
        LazyLock::force(re);
    }

    #[cfg(test)]
    #[test]
    fn may_be_number_only_skips_what_no_pattern_matches() {
        let patterns: [&Regex; 4] = [&INT_BASE8, &INT_BASE10, &INT_BASE16, &FLOAT];
        for input in v1_x::NUMBER_EDGES {
            if !v1_x::may_be_number(input) {
                for re in patterns {
                    assert!(!re.is_match(input), "{re} matches {input:?}");
                }
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn is_plain_decimal_matches_int_base10() {
        for input in v1_x::NUMBER_EDGES {
            assert_eq!(
                is_plain_decimal(input),
                INT_BASE10.is_match(input),
                "{input:?}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use indoc::*;
    use miette::Diagnostic;
    use nu_protocol::*;
    use nu_test_support::prelude::*;
    use rstest::*;

    const FIXTURE: &str = include_str!("../../../../tests/fixtures/formats/yaml/sample.yaml");
    const SPAN: Span = Span::test_data();
    const NULL: () = ();

    #[test]
    fn parse_fixture_properly() -> Result {
        let yaml = FIXTURE.into_spanned(SPAN);
        let options = ParseOptions::default();
        parse(yaml, SPAN, options)?;
        Ok(())
    }

    #[rstest]
    #[case::double_curly_braces_with_quotes(
        r#"value: "{{ something }}""#, 
        test_record! { "value" => "{{ something }}" }
    )]
    fn parse_problematic(#[case] input: &str, #[case] expected: Value) -> Result {
        let yaml = input.into_spanned(SPAN);
        let options = ParseOptions::default();
        let parsed = parse(yaml, SPAN, options)?;
        assert_eq!(parsed, expected);
        Ok(())
    }

    #[rstest]
    #[case::unsupported_key_mapping(
        "value: {{ something }}",
        "shell::yaml::parse::unsupported_key"
    )]
    #[case::unsupported_key_sequence(
        "value: {[ something ]}",
        "shell::yaml::parse::unsupported_key"
    )]
    fn parse_error(#[case] input: &str, #[case] expected: &str) {
        let yaml = input.into_spanned(SPAN);
        let options = ParseOptions::default();
        let err = parse(yaml, SPAN, options).unwrap_err();
        let code = err.code().unwrap().to_string();
        assert_eq!(code, expected);
    }

    #[test]
    fn test_consistent_mapping_ordering() -> Result {
        let test_yaml = Spanned {
            span: SPAN,
            item: indoc! {"
                - a: b
                  b: c
                - a: g
                  b: h
            "},
        };

        let expected = [
            test_record! {
                "a" => "b",
                "b" => "c",
            },
            test_record! {
                "a" => "g",
                "b" => "h"
            },
        ];

        // In a previous implementation the ordering of columns was non-deterministic.
        // It would take a few executions of the YAML conversion to see this ordering difference.
        // This loop should be far more than enough to catch a regression.
        for i in 1..1000 {
            let parsed = parse(test_yaml, SPAN, ParseOptions::default())?;
            // Unfortunately the `eq`` function for `Value`` doesn't compare well enough to detect
            // ordering errors in List columns or values.

            let parsed = parsed.into_list()?;
            assert_eq!(expected.len(), parsed.len(), "iteration {i}");

            for (j, expected) in expected.iter().enumerate() {
                let expected = expected.as_record()?;
                let parsed = parsed[j].as_record()?;
                assert!(
                    expected.columns().eq(parsed.columns()),
                    "record {j}, iteration {i}"
                );
                assert!(
                    expected.values().eq(parsed.values()),
                    "record {j}, iteration {i}"
                );
            }
        }

        Ok(())
    }

    #[rstest]
    #[case("Key: !Value ${TEST}-Test-role")]
    #[case("Key: !Value test-${TEST}")]
    #[case("Key: !Value")]
    #[case("Key: !True")]
    #[case("Key: !123")]
    fn ignore_unknown_tags(#[case] input: &str) {
        let yaml = input.into_spanned(SPAN);
        let options = ParseOptions::default().with_ignore_tags(true);
        assert!(parse(yaml, SPAN, options).is_ok());
    }

    #[rstest]
    #[case::auto_single(ParseMultiple::Auto, "value", "value")]
    #[case::auto_multiple(ParseMultiple::Auto, "--- value\n--- other", ["value", "other"])]
    #[case::list_single(ParseMultiple::ForceList, "value", ["value"])]
    #[case::list_multiple(ParseMultiple::ForceList, "--- value\n--- other", ["value", "other"])]
    fn parse_multiple_documents(
        #[case] multiple: ParseMultiple,
        #[case] input: &str,
        #[case] expected: impl IntoValue,
    ) -> Result {
        let yaml = input.into_spanned(SPAN);
        let options = ParseOptions::default().with_multiple(multiple);
        let parsed = parse(yaml, SPAN, options)?;
        assert_eq!(parsed, expected.into_value(SPAN));
        Ok(())
    }

    #[test]
    fn parse_multiple_force_single_rejects_multiple_documents() {
        let yaml = "--- value\n--- other".into_spanned(SPAN);
        let options = ParseOptions::default().with_multiple(ParseMultiple::ForceSingle);
        let err = parse(yaml, SPAN, options).unwrap_err();
        let code = err.code().unwrap().to_string();
        assert_eq!(code, "shell::yaml::parse::too_many_documents");
    }

    #[test]
    fn parse_anchors_do_not_cross_document_boundaries() {
        let yaml = "--- &anchor value\n--- *anchor".into_spanned(SPAN);
        let err = parse(yaml, SPAN, ParseOptions::default()).unwrap_err();
        let code = err.code().unwrap().to_string();
        assert_eq!(code, "shell::yaml::parse::scan");
    }

    #[rstest]
    #[case::yaml_1_1(Spec::V1_1, true)]
    #[case::yaml_1_2(Spec::V1_2, "yes")]
    fn parse_spec_controls_scalar_resolution(
        #[case] spec: Spec,
        #[case] expected: impl IntoValue,
    ) -> Result {
        let yaml = "yes".into_spanned(SPAN);
        let options = ParseOptions::default().with_spec(spec);
        let parsed = parse(yaml, SPAN, options)?;
        assert_eq!(parsed, expected.into_value(SPAN));
        Ok(())
    }

    #[test]
    fn parse_document_version_directive_overrides_spec_locally() -> Result {
        let yaml = indoc! {"
            %YAML 1.1
            ---
            yes
            ...
            ---
            yes
            ...
            %YAML 1.2
            ---
            yes
        "}
        .into_spanned(SPAN);
        let parsed = parse(yaml, SPAN, ParseOptions::default())?;
        assert_eq!(parsed, test_list![true, "yes", "yes"].into_value(SPAN));

        let yaml_under_1_1 = indoc! {"
            %YAML 1.2
            ---
            yes
            ...
            ---
            yes
        "}
        .into_spanned(SPAN);
        let parsed_under_1_1 = parse(
            yaml_under_1_1,
            SPAN,
            ParseOptions::default().with_spec(Spec::V1_1),
        )?;
        assert_eq!(parsed_under_1_1, test_list![true, true].into_value(SPAN));

        let parsed_under_1_2 = parse(
            "%YAML 1.1\n---\n010\n".into_spanned(SPAN),
            SPAN,
            ParseOptions::default().with_spec(Spec::V1_2),
        )?;
        assert_eq!(parsed_under_1_2, Value::test_int(10));

        let tagged_1_1 = "%YAML 1.1\n---\n!duration 1_000\n".into_spanned(SPAN);
        let parsed_tagged = parse(tagged_1_1, SPAN, ParseOptions::default())?;
        assert_eq!(parsed_tagged, Value::test_duration(1000));

        Ok(())
    }

    #[rstest]
    #[case::yaml_1_0_as_1_1("%YAML 1.0\n---\nyes\n", Value::test_bool(true))]
    #[case::yaml_1_3_as_1_2("%YAML 1.3\n---\nyes\n", Value::test_string("yes"))]
    fn parse_other_minor_versions(#[case] input: &str, #[case] expected: Value) -> Result {
        assert_eq!(
            parse(input.into_spanned(SPAN), SPAN, ParseOptions::default())?,
            expected
        );
        Ok(())
    }

    #[rstest]
    #[case::yaml_1_1_decimal(Spec::V1_1, "-9223372036854775808")]
    #[case::yaml_1_1_underscores(Spec::V1_1, "-9_223_372_036_854_775_808")]
    #[case::yaml_1_1_hex(Spec::V1_1, "-0x8000000000000000")]
    #[case::yaml_1_1_binary(Spec::V1_1, &format!("-0b1{}", "0".repeat(63)))]
    #[case::yaml_1_2_decimal(Spec::V1_2, "-9223372036854775808")]
    fn parse_smallest_int(#[case] spec: Spec, #[case] input: &str) -> Result {
        let options = ParseOptions::default().with_spec(spec);
        let parsed = parse(input.into_spanned(SPAN), SPAN, options)?;
        assert_eq!(parsed, i64::MIN.into_value(SPAN));
        Ok(())
    }

    #[test]
    fn parse_unknown_tags_are_rejected_by_default() {
        let yaml = "key: !Unknown value".into_spanned(SPAN);
        let err = parse(yaml, SPAN, ParseOptions::default()).unwrap_err();
        let code = err.code().unwrap().to_string();
        assert_eq!(code, "shell::yaml::parse::tag::unknown");
    }

    #[rstest]
    #[case::normal_tags(
        ParseOptions::default(),
        test_record! { "size" => Value::test_filesize(1024) }
    )]
    #[case::ignored_tags(
        ParseOptions::default().with_ignore_tags(true),
        test_record! { "size" => 1024 }
    )]
    fn parse_ignore_tags_controls_known_tag_resolution(
        #[case] options: ParseOptions,
        #[case] expected: impl IntoValue,
    ) -> Result {
        let yaml = "size: !filesize 1024".into_spanned(SPAN);
        let parsed = parse(yaml, SPAN, options)?;
        assert_eq!(parsed, expected.into_value(SPAN));
        Ok(())
    }

    #[test]
    fn parse_key_resolution_strict_rejects_non_string_plain_keys() {
        let yaml = "true: value".into_spanned(SPAN);
        let err = parse(yaml, SPAN, ParseOptions::default()).unwrap_err();
        let code = err.code().unwrap().to_string();
        assert_eq!(code, "shell::yaml::parse::unsupported_key");
    }

    #[test]
    fn parse_key_resolution_verbatim_keeps_plain_key_text() -> Result {
        let yaml = "true: value".into_spanned(SPAN);
        let options = ParseOptions::default().with_key_resolution(KeyResolution::Verbatim);
        let parsed = parse(yaml, SPAN, options)?;
        assert_eq!(parsed, test_record! { "true" => "value" });
        Ok(())
    }

    #[test]
    fn parse_spec_and_key_resolution_overlap() -> Result {
        let yaml = "yes: value".into_spanned(SPAN);
        let options = ParseOptions::default()
            .with_spec(Spec::V1_1)
            .with_key_resolution(KeyResolution::Verbatim);
        let parsed = parse(yaml, SPAN, options)?;
        assert_eq!(parsed, test_record! { "yes" => "value" });
        Ok(())
    }

    fn parse_yaml_v1_1<T: FromValue>(input: &str) -> Result<T> {
        let yaml = input.into_spanned(SPAN);
        let options = ParseOptions::default()
            .with_spec(Spec::V1_1)
            .with_key_resolution(KeyResolution::Verbatim);
        let parsed = parse(yaml, SPAN, options)?;
        Ok(T::from_value(parsed)?)
    }

    #[test]
    fn spec_type_binary() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/binary.yaml");
        let record: Record = parse_yaml_v1_1(yaml)?;
        let expected = include_bytes!("../../../../tests/fixtures/formats/yaml/binary.gif");
        assert_eq!(record["canonical"].as_binary()?, expected);
        assert_eq!(record["generic"].as_binary()?, expected);
        assert_eq!(
            record["description"].as_str()?,
            "The binary value above is a tiny arrow encoded as a gif image."
        );

        Ok(())
    }

    #[test]
    #[expect(
        clippy::bool_assert_comparison,
        reason = "this asserts equality of values, not plain boolean checks"
    )]
    fn spec_type_bool() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/bool.yaml");
        let record: Record = parse_yaml_v1_1(yaml)?;
        assert_eq!(record["canonical"].as_bool()?, true);
        assert_eq!(record["answer"].as_bool()?, false);
        assert_eq!(record["logical"].as_bool()?, true);
        assert_eq!(record["option"].as_bool()?, true);
        Ok(())
    }

    #[test]
    fn spec_type_float() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/float.yaml");
        let record: Record = parse_yaml_v1_1(yaml)?;
        assert_eq!(record["canonical"].as_float()?, 6.8523015e+5);
        assert_eq!(record["exponential"].as_float()?, 685.230_15e+03);
        assert_eq!(record["fixed"].as_float()?, 685_230.15);
        assert_eq!(
            record["sexagesimal"].as_float()?,
            190. * 60. * 60. + 20. * 60. + 30.15
        );
        assert_eq!(record["negative infinity"].as_float()?, f64::NEG_INFINITY);
        assert!(record["not a number"].as_float()?.is_nan());
        Ok(())
    }

    #[test]
    fn spec_type_int() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/int.yaml");
        let record: Record = parse_yaml_v1_1(yaml)?;
        assert_eq!(record["canonical"].as_int()?, 685230);
        assert_eq!(record["decimal"].as_int()?, 685_230);
        assert_eq!(record["octal"].as_int()?, 0o2472256);
        assert_eq!(record["hexadecimal"].as_int()?, 0x_0A_74_AE);
        assert_eq!(record["binary"].as_int()?, 0b1010_0111_0100_1010_1110);
        assert_eq!(
            record["sexagesimal"].as_int()?,
            190 * 60 * 60 + 20 * 60 + 30
        );
        Ok(())
    }

    #[test]
    fn spec_type_map() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/map.yaml");
        let record: Record = parse_yaml_v1_1(yaml)?;
        let block_style = record["Block style"].as_record()?;
        assert_eq!(block_style["Clark"].as_str()?, "Evans");
        assert_eq!(block_style["Brian"].as_str()?, "Ingerson");
        assert_eq!(block_style["Oren"].as_str()?, "Ben-Kiki");
        let flow_style = record["Flow style"].as_record()?;
        assert_eq!(flow_style["Clark"].as_str()?, "Evans");
        assert_eq!(flow_style["Brian"].as_str()?, "Ingerson");
        assert_eq!(flow_style["Oren"].as_str()?, "Ben-Kiki");
        Ok(())
    }

    #[test]
    fn spec_type_merge() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/merge.yaml");
        let list: Vec<Value> = dbg!(parse_yaml_v1_1(yaml)?);
        let [
            center,
            left,
            big,
            small,
            explicit_keys,
            merge_one_map,
            merge_multiple_maps,
            override_,
        ] = list.try_into().unwrap();

        assert_eq!(center, test_record! { "x" => 1, "y" => 2 }, "CENTER");
        assert_eq!(left, test_record! { "x" => 0, "y" => 2 }, "LEFT");
        assert_eq!(big, test_record! { "r" => 10 }, "BIG");
        assert_eq!(small, test_record! { "r" => 1 }, "SMALL");

        assert_eq!(
            explicit_keys,
            test_record! {
                "x" => 1,
                "y" => 2,
                "r" => 10,
                "label" => "center/big",
            },
            "Explicit keys"
        );

        assert_eq!(
            merge_one_map,
            test_record! {
                "x" => 1,
                "y" => 2,
                "r" => 10,
                "label" => "center/big",
            },
            "Merge one map"
        );

        assert_eq!(
            merge_multiple_maps,
            test_record! {
                "x" => 1,
                "y" => 2,
                "r" => 10,
                "label" => "center/big",
            },
            "Merge multiple maps"
        );

        assert_eq!(
            override_,
            test_record! {
                "r" => 10,
                "x" => 1,
                "y" => 2,
                "label" => "center/big",
            },
            "Override"
        );

        Ok(())
    }

    #[test]
    fn spec_type_null() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/null.yaml");
        let documents: Vec<Value> = parse_yaml_v1_1(yaml)?;
        let [null, mapping, sparse] = documents.try_into().unwrap();

        assert!(null.is_nothing());

        assert_eq!(
            mapping,
            test_record! {
                "empty" => NULL,
                "canonical" => NULL,
                "english" => NULL,
                "~" => "null key"
            }
        );

        assert_eq!(
            sparse.as_record()?["sparse"],
            test_list![NULL, "2nd entry", NULL, "4th entry", NULL]
        );

        Ok(())
    }

    #[test]
    fn spec_type_omap() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/omap.yaml");
        let record: Record = parse_yaml_v1_1(yaml)?;

        assert_eq!(
            record["Bestiary"],
            test_record! {
                "aardvark" => "African pig-like ant eater. Ugly.",
                "anteater" => "South-American ant eater. Two species.",
                "anaconda" => "South-American constrictor snake. Scaly.",
            }
        );

        assert_eq!(
            record["Numbers"],
            test_record! {
                "one" => 1,
                "two" => 2,
                "three" => 3,
            }
        );

        Ok(())
    }

    #[test]
    fn spec_type_pairs() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/pairs.yaml");
        let record: Record = parse_yaml_v1_1(yaml)?;

        assert_eq!(
            record["Block tasks"],
            test_table![
                ["key", "value"];
                ["meeting", "with team."],
                ["meeting", "with boss."],
                ["break", "lunch."],
                ["meeting", "with client."]
            ]
        );

        assert_eq!(
            record["Flow tasks"],
            test_table![
                ["key", "value"];
                ["meeting", "with team"],
                ["meeting", "with boss"]
            ]
        );

        Ok(())
    }

    #[test]
    fn spec_type_seq() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/seq.yaml");
        let record: Record = parse_yaml_v1_1(yaml)?;

        assert_eq!(
            record["Block style"],
            test_list![
                "Mercury", "Venus", "Earth", "Mars", "Jupiter", "Saturn", "Uranus", "Neptune",
                "Pluto",
            ]
        );

        assert_eq!(
            record["Flow style"],
            test_list![
                "Mercury", "Venus", "Earth", "Mars", "Jupiter", "Saturn", "Uranus", "Neptune",
                "Pluto",
            ]
        );

        Ok(())
    }

    #[test]
    fn spec_type_set() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/set.yaml");
        let record: Record = parse_yaml_v1_1(yaml)?;

        assert_eq!(
            record["baseball players"],
            test_list!["Mark McGwire", "Sammy Sosa", "Ken Griffey",]
        );

        assert_eq!(
            record["baseball teams"],
            test_list!["Boston Red Sox", "Detroit Tigers", "New York Yankees"]
        );

        Ok(())
    }

    #[test]
    fn spec_type_str() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/str.yaml");
        let record: Record = parse_yaml_v1_1(yaml)?;
        assert_eq!(record["string"].as_str()?, "abcd");
        Ok(())
    }

    #[test]
    fn spec_type_timestamp() -> Result {
        let yaml = include_str!("../../../../tests/fixtures/formats/yaml/timestamp.yaml");
        let record: Record = parse_yaml_v1_1(yaml)?;

        assert_eq!(
            record["canonical"].as_date()?,
            "2001-12-15T02:59:43.1Z".parse::<DateTime>().unwrap()
        );
        assert_eq!(
            record["valid iso8601"].as_date()?,
            "2001-12-14T21:59:43.10-05:00".parse::<DateTime>().unwrap()
        );
        assert_eq!(
            record["space separated"].as_date()?,
            "2001-12-14T21:59:43.10-05:00".parse::<DateTime>().unwrap()
        );
        assert_eq!(
            record["no time zone (Z)"].as_date()?,
            "2001-12-15T02:59:43.10Z".parse::<DateTime>().unwrap()
        );
        assert_eq!(
            record["date (00:00:00Z)"].as_date()?,
            "2002-12-14T00:00:00Z".parse::<DateTime>().unwrap()
        );

        Ok(())
    }

    /// A leap second reads as second 59, as nushell's other date readers do; second 61 is no
    /// time.
    #[test]
    fn timestamp_second_60() -> Result {
        let record: Record = parse_yaml_v1_1("leap: 2016-12-31T23:59:60.5Z")?;
        assert_eq!(
            record["leap"].as_date()?,
            "2016-12-31T23:59:59.5Z".parse::<DateTime>().unwrap()
        );
        assert!(parse_yaml_v1_1::<Record>("late: 2016-12-31T23:59:61Z").is_err());
        Ok(())
    }

    /// The timestamp grammar allows a trailing dot with no fractional digits.
    #[test]
    fn parse_timestamp_empty_fraction() -> Result {
        let record: Record = parse_yaml_v1_1(
            "implicit: 2001-12-15T02:59:43.\nexplicit: !!timestamp 2001-12-15T02:59:43.Z",
        )?;
        let expected = "2001-12-15T02:59:43Z".parse::<DateTime>().unwrap();
        assert_eq!(record["implicit"].as_date()?, expected);
        assert_eq!(record["explicit"].as_date()?, expected);
        Ok(())
    }
}
