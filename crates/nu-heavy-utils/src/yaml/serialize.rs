//! YAML serialization.
//!
//! This module implements the YAML serializer by using [`serde_saphyr`].
//!
//! Usually, [`serde_saphyr`] is designed without an intermediate YAML value representation.
//! It serializes application data types directly instead.
//!
//! For us, [`Value`] is already the data model we need to preserve pretty much as is.
//! To get a more controlled conversion into YAML, we use [`YamlValue`] here.
//! This lets us bypass the [`Serialize`] and [`Deserialize`](serde::Deserialize)
//! implementations directly on [`Value`] and use our own more specific handling.
//!
//! The serializer is built around [`serde`], but that limits how much extra context we can pass
//! into serialization.
//! To work around this, we use [`thread_local`]s to keep context data around even though we cannot
//! pass it through the serializer directly.
//!
//! Since serialization never leaves the current thread, this is safe while still allowing multiple
//! threads to serialize to YAML at the same time.
//! This design is pretty delicate though, so nothing from the serializer internals is exposed.
//!
//! Local tags are emitted via [`Tagged`], while global core tags (`!!binary`, `!!timestamp`) and
//! document directives/separators use [`FmtHandle`] to write to the underlying string around the
//! [`YamlSerializer`](serde_saphyr::ser::YamlSerializer) so shorthand `!!` tags stay intact.
//!
//! This documentation is private to the implementors, as this module itself is not public.
//! Only [`serialize`], [`SerializeOptions`], and their field types are public.

use crate::yaml::{KnownTag, Spec, error::SerializeError};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64_STANDARD};
use nu_protocol::{
    BlockId, FromValue, Range, ShellError, Span, Value,
    ast::CellPath,
    engine::{Closure, EngineState, StateWorkingSet},
};
use nu_utils::FmtHandle;
use scopeguard::defer;
use serde::{
    Serialize,
    ser::{Error, SerializeMap},
};
use serde_saphyr::{
    DoubleQuoted, FlowMap, FlowSeq, FoldStr, LitStr, Serializer, SingleQuoted, Tagged, ser_options,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    fmt::{self, Write},
};

/// Options for serializing YAML.
///
/// Use this to configure how the serializer works.
///
/// This type provides builder-style setters directly, so options can be chained while building it.
///
/// ```rust
/// # use nu_heavy_utils::yaml::*;
/// #
/// let options = SerializeOptions::default()
///     .with_spec(Spec::V1_2)
///     .with_multiple(true)
///     .with_add_directives(true)
///     .with_indent(4);
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, better_default::Default)]
pub struct SerializeOptions {
    /// Configure which YAML spec to follow.
    pub spec: Spec,

    /// Configure how values are serialized when they cannot round-trip cleanly.
    ///
    /// Some values can be written to YAML, but cannot be parsed back into the original type without
    /// losing information.
    /// This option controls how those values are handled.
    pub non_roundtrip: NonRoundtrip,

    /// Treat the input as a list of documents and serialize it as a multi-document YAML stream.
    pub multiple: bool,

    /// Add directives at the start of the document.
    ///
    /// These include the YAML version and the Nushell tag directive.
    pub add_directives: bool,

    /// Configure how many spaces are used for indentation.
    #[default(2)]
    pub indent: usize,

    /// List indentation style for nested lists.
    pub list_indent_style: ListIndentStyle,

    /// Configure how strings are quoted.
    pub quote_style: QuoteStyle,
}

impl SerializeOptions {
    /// Sets [`spec`](Self::spec).
    #[must_use]
    pub fn with_spec(mut self, value: Spec) -> Self {
        self.spec = value;
        self
    }

    /// Sets [`non_roundtrip`](Self::non_roundtrip).
    #[must_use]
    pub fn with_non_roundtrip(mut self, value: NonRoundtrip) -> Self {
        self.non_roundtrip = value;
        self
    }

    /// Sets [`multiple`](Self::multiple).
    #[must_use]
    pub fn with_multiple(mut self, value: bool) -> Self {
        self.multiple = value;
        self
    }

    /// Sets [`add_directives`](Self::add_directives).
    #[must_use]
    pub fn with_add_directives(mut self, value: bool) -> Self {
        self.add_directives = value;
        self
    }

    /// Sets [`indent`](Self::indent).
    #[must_use]
    pub fn with_indent(mut self, value: usize) -> Self {
        self.indent = value;
        self
    }

    /// Sets [`list_indent_style`](Self::list_indent_style).
    #[must_use]
    pub fn with_list_indent_style(mut self, value: ListIndentStyle) -> Self {
        self.list_indent_style = value;
        self
    }

    /// Sets [`quote_style`](Self::quote_style).
    #[must_use]
    pub fn with_quote_style(mut self, value: QuoteStyle) -> Self {
        self.quote_style = value;
        self
    }
}

/// Configure how non-roundtrippable values are serialized.
#[derive(Debug, Clone, Default)]
pub enum NonRoundtrip {
    /// Error on non-roundtrippable values.
    #[default]
    Error,

    /// Serialize non-roundtrippable values as `null`.
    Null,

    /// Serialize non-roundtrippable values using a lossy representation.
    ///
    /// This keeps more information in the YAML output, but it might not deserialize back into the
    /// exact original type.
    Lossy {
        /// Engine state is required to serialize closures this way.
        engine_state: Box<EngineState>,
    },
}

/// Configure how nested lists should be indented.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, FromValue)]
pub enum ListIndentStyle {
    /// Use the compact list indentation format. No extra indentation for list entries.
    #[default]
    Compact,

    /// Indent list entries one level from their root.
    Indented,
}

/// Configure how strings are quoted.
#[derive(Debug, Clone, Copy, Default, FromValue)]
pub enum QuoteStyle {
    /// Pick the quote style automatically.
    #[default]
    Auto,

    /// Use single quotes for strings.
    Single,

    /// Use double quotes for strings.
    Double,
}

/// Serialize a [`Value`] into a YAML string.
///
/// See [`SerializeOptions`] for configurable output behavior.
/// `span` is used for serialization errors.
pub fn serialize(
    value: &Value,
    span: Span,
    options: SerializeOptions,
) -> Result<String, ShellError> {
    let spec = options.spec;
    let multiple = options.multiple;
    let add_directives = options.add_directives;

    let ser_options = ser_options! {
        indent_step: options.indent,
        compact_list_indent: match options.list_indent_style {
            ListIndentStyle::Compact => true,
            ListIndentStyle::Indented => false,
        },
        yaml_12: match spec {
            Spec::V1_1 => false,
            Spec::V1_2 => true,
        },
        no_lang_directive: true,
    };

    // set options to thread local but remove it after to free the potential lingering engine state
    OPTIONS.set(options);
    defer!(OPTIONS.set(SerializeOptions::default()));

    let mut writer = FmtHandle::new(String::new());
    WRITER.set(Some(writer.clone()));
    CONTAINERS.with_borrow_mut(Vec::clear);
    let mut serializer = Serializer::with_options(&mut writer, ser_options)
        .map_err(|err| SerializeError::Serializer { err, span })?;

    // attention: suppresses any output from f, also don't call serializer inside this
    fn with_writer<F: Fn(&mut FmtHandle<String>) -> R, R>(f: F) {
        WRITER.with_borrow_mut(|writer| {
            if let Some(writer) = writer {
                f(writer);
            }
        })
    }

    let write_directives = |writer: &mut FmtHandle<String>| {
        match spec {
            Spec::V1_1 => writeln!(writer, "%YAML 1.1"),
            Spec::V1_2 => writeln!(writer, "%YAML 1.2"),
        }?;
        writeln!(writer, "%TAG ! {}", KnownTag::NUSHELL_PREFIX)?;
        fmt::Result::Ok(())
    };

    if multiple {
        let values = value.as_list()?;
        let mut first = true;
        for value in values {
            if add_directives {
                with_writer(|writer| {
                    write_directives(writer)?;
                    writeln!(writer, "---")?;
                    fmt::Result::Ok(())
                });
            } else {
                match first {
                    true => first = false,
                    false => with_writer(|writer| writeln!(writer, "---")),
                }
            }

            let value = YamlValue::try_from_value(value, span)?;
            value
                .serialize(&mut serializer)
                .map_err(|err| SerializeError::Serializer { err, span })?;

            if add_directives {
                with_writer(|writer| writeln!(writer, "..."));
            }
        }
    } else {
        if add_directives {
            with_writer(|writer| {
                write_directives(writer)?;
                writeln!(writer, "---")?;
                fmt::Result::Ok(())
            });
        }

        let value = YamlValue::try_from_value(value, span)?;
        value
            .serialize(&mut serializer)
            .map_err(|err| SerializeError::Serializer { err, span })?;
    }

    Ok(writer.take())
}

/// Serialize a [`Value`] into a YAML string during const evaluation.
///
/// Like [`serialize`], except closures whose blocks only exist in `working_set` are resolved
/// from `working_set` when using [`NonRoundtrip::Lossy`].
pub fn serialize_const(
    value: &Value,
    span: Span,
    options: SerializeOptions,
    working_set: &StateWorkingSet,
) -> Result<String, ShellError> {
    let new_blocks = working_set.permanent().num_blocks()..working_set.num_blocks();
    if matches!(options.non_roundtrip, NonRoundtrip::Lossy { .. }) && !new_blocks.is_empty() {
        let mut sources = HashMap::new();
        collect_working_set_closures(value, working_set, &new_blocks, &mut sources);
        if !sources.is_empty() {
            CLOSURE_SOURCES.set(sources);
            defer!(CLOSURE_SOURCES.with_borrow_mut(HashMap::clear));
            return serialize(value, span, options);
        }
    }
    serialize(value, span, options)
}

fn collect_working_set_closures(
    value: &Value,
    working_set: &StateWorkingSet,
    new_blocks: &std::ops::Range<usize>,
    sources: &mut HashMap<BlockId, Option<String>>,
) {
    match value {
        Value::Closure { val, .. } if new_blocks.contains(&val.block_id.get()) => {
            sources.entry(val.block_id).or_insert_with(|| {
                working_set.get_block(val.block_id).span.map(|span| {
                    String::from_utf8_lossy(working_set.get_span_contents(span)).into_owned()
                })
            });
        }
        Value::List { vals, .. } => {
            for item in vals {
                collect_working_set_closures(item, working_set, new_blocks, sources);
            }
        }
        Value::Record { val, .. } => {
            for (_, item) in val.iter() {
                collect_working_set_closures(item, working_set, new_blocks, sources);
            }
        }
        _ => {}
    }
}

thread_local! {
    static WRITER: RefCell<Option<FmtHandle<String>>> = const { RefCell::new(None) };
    static CONTAINERS: RefCell<Vec<Container>> = const { RefCell::new(Vec::new()) };
    static OPTIONS: RefCell<SerializeOptions> = RefCell::new(SerializeOptions::default());
    static CLOSURE_SOURCES: RefCell<HashMap<BlockId, Option<String>>> = RefCell::new(HashMap::new());
}

// Global core tags (`!!binary`, `!!timestamp`) are written directly to the underlying string
// before handing the value to serde_saphyr, because `Tagged` cannot emit `!!` shorthand tags.
// The spacing around those tags depends on whether the value is in a mapping or sequence, so keep
// a small container stack alongside serde's serializer state. Local `!` tags use `Tagged`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Container {
    Map,
    Seq,
}

impl Container {
    fn push(self) {
        CONTAINERS.with_borrow_mut(|containers| containers.push(self));
    }

    fn pop(self) {
        CONTAINERS.with_borrow_mut(|containers| {
            let popped = containers
                .pop()
                .expect("container stack is popped only after a push");
            debug_assert!(popped == self, "container stack push/pop mismatch");
        });
    }

    fn current() -> Option<Self> {
        CONTAINERS.with_borrow(|containers| containers.last().copied())
    }
}

#[expect(
    unused,
    reason = "in the future we may store styles of values, then these would allow restoring them"
)]
enum YamlValue<'v> {
    // Flow variants are not constructed yet.
    // Once they are, make sure they update the container stack correctly for tagged values
    // nested inside them.

    // untagged types
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(&'v str),
    FoldStr(FoldStr<'v>),
    LitStr(LitStr<'v>),
    Map(YamlMap<'v>),
    FlowMap(FlowMap<Vec<(&'v str, YamlValue<'v>)>>),
    Seq(YamlSeq<'v>),
    FlowSeq(FlowSeq<Vec<YamlValue<'v>>>),
    Null,

    // tagged types
    Glob(&'v str),
    Filesize(i64),
    Duration(i64),
    Date(&'v nu_protocol::DateTime),
    Range(&'v Range),
    Closure(&'v Closure),
    Error(&'v ShellError),
    Binary(&'v [u8]),
    CellPath(&'v CellPath),
}

impl Serialize for YamlValue<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        // Formatted only by the tagged variants below; most values have no tag to write.
        let tag = self.tag();
        fn serialize_local_tag<S: serde::Serializer>(
            serializer: S,
            tag: KnownTag,
            value: impl Serialize,
        ) -> Result<S::Ok, S::Error> {
            Tagged(value, Some(tag.to_string())).serialize(serializer)
        }

        // Preserve `!!binary` and `!!timestamp` shorthand output: `serde_saphyr::Tagged`
        // treats `!` prefixes as local tags (percent-encoding a second `!`) and emits
        // global URIs verbatim as `!<tag:yaml.org,2002:...>`.
        fn serialize_core_tag<S: serde::Serializer>(
            serializer: S,
            tag: KnownTag,
            value: impl Serialize,
        ) -> Result<S::Ok, S::Error> {
            WRITER.with_borrow_mut(|writer| {
                let writer = writer
                    .as_mut()
                    .expect("writer set before calling any serialization");

                if Container::current() == Some(Container::Map) {
                    writer
                        .write_char(' ')
                        .expect("infallible for writes to string");
                }

                write!(writer, "{tag}").expect("infallible for writes to string");

                if Container::current() != Some(Container::Map) {
                    writer
                        .write_char(' ')
                        .expect("infallible for writes to string");
                }

                value.serialize(serializer)
            })
        }

        let serialize_closure = |closure: &Closure, serializer: S| {
            OPTIONS.with_borrow(|options| match &options.non_roundtrip {
                NonRoundtrip::Null => serializer.serialize_unit(),
                NonRoundtrip::Lossy { engine_state } => {
                    let cached = CLOSURE_SOURCES
                        .with_borrow(|sources| sources.get(&closure.block_id).cloned());
                    if let Some(contents) = cached {
                        if let Some(contents) = contents {
                            return serialize_local_tag(serializer, tag, contents);
                        } else {
                            return Err(S::Error::custom(SerializeError::CLOSURE_SPAN_NOT_FOUND));
                        }
                    }

                    let block = engine_state.try_get_block(closure.block_id);
                    if let Some(span) = block.and_then(|block| block.span) {
                        let contents = engine_state.get_span_contents(span);
                        let contents = String::from_utf8_lossy(contents);
                        serialize_local_tag(serializer, tag, contents)
                    } else if block.is_some() {
                        Err(S::Error::custom(SerializeError::CLOSURE_SPAN_NOT_FOUND))
                    } else {
                        Err(S::Error::custom(SerializeError::CLOSURE_BLOCK_NOT_FOUND))
                    }
                }
                NonRoundtrip::Error => {
                    Err(S::Error::custom(SerializeError::NON_ROUNDTRIPPABLE_CLOSURE))
                }
            })
        };

        let serialize_str = |str: &str, serializer: S| {
            OPTIONS.with_borrow(|options| match options.quote_style {
                QuoteStyle::Auto => str.serialize(serializer),
                QuoteStyle::Single => SingleQuoted(str).serialize(serializer),
                QuoteStyle::Double => DoubleQuoted(str).serialize(serializer),
            })
        };

        let serialize_error = |error: &ShellError, serializer: S| {
            OPTIONS.with_borrow(|options| match &options.non_roundtrip {
                NonRoundtrip::Null => serializer.serialize_unit(),
                NonRoundtrip::Lossy { .. } => serialize_local_tag(serializer, tag, error),
                NonRoundtrip::Error => {
                    Err(S::Error::custom(SerializeError::NON_ROUNDTRIPPABLE_ERROR))
                }
            })
        };

        let serialize_binary = |bytes: &[u8], serializer: S| {
            serialize_core_tag(serializer, tag, BASE64_STANDARD.encode(bytes))
        };

        match self {
            // untagged types
            YamlValue::Bool(bool) => bool.serialize(serializer),
            YamlValue::Int(int) => int.serialize(serializer),
            YamlValue::Float(float) => float.serialize(serializer),
            YamlValue::Str(str) => serialize_str(str, serializer),
            YamlValue::FoldStr(fold_str) => fold_str.serialize(serializer),
            YamlValue::LitStr(lit_str) => lit_str.serialize(serializer),
            YamlValue::Map(yaml_map) => yaml_map.serialize(serializer),
            YamlValue::FlowMap(flow_map) => flow_map.serialize(serializer),
            YamlValue::Seq(yaml_seq) => yaml_seq.serialize(serializer),
            YamlValue::FlowSeq(flow_seq) => flow_seq.serialize(serializer),
            YamlValue::Null => serializer.serialize_unit(),

            // tagged types, requires a bit more work
            YamlValue::Glob(glob) => serialize_local_tag(serializer, tag, glob),
            YamlValue::Filesize(filesize) => serialize_local_tag(serializer, tag, filesize),
            YamlValue::Duration(duration) => serialize_local_tag(serializer, tag, duration),
            YamlValue::Date(date_time) => serialize_core_tag(serializer, tag, date_time),
            YamlValue::Range(range) => serialize_local_tag(serializer, tag, range),
            YamlValue::Closure(closure) => serialize_closure(closure, serializer),
            YamlValue::Error(shell_error) => serialize_error(shell_error, serializer),
            YamlValue::Binary(bytes) => serialize_binary(bytes, serializer),
            YamlValue::CellPath(cell_path) => serialize_local_tag(serializer, tag, cell_path),
        }
    }
}

struct YamlMap<'v>(Vec<(&'v str, YamlValue<'v>)>);

impl Serialize for YamlMap<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut map = serializer.serialize_map(self.0.len().into())?;
        Container::Map.push();
        defer!(Container::Map.pop());
        for (key, value) in self.0.iter() {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

struct YamlSeq<'v>(Vec<YamlValue<'v>>);

impl Serialize for YamlSeq<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        Container::Seq.push();
        defer!(Container::Seq.pop());
        self.0.serialize(serializer)
    }
}

impl<'v> YamlValue<'v> {
    fn tag(&self) -> KnownTag {
        match self {
            YamlValue::Bool(_) => KnownTag::Bool,
            YamlValue::Int(_) => KnownTag::Int,
            YamlValue::Float(_) => KnownTag::Float,
            YamlValue::Str(_) | YamlValue::FoldStr(_) | YamlValue::LitStr(_) => KnownTag::Str,
            YamlValue::Map(_) | YamlValue::FlowMap(_) => KnownTag::Map,
            YamlValue::Seq(_) | YamlValue::FlowSeq(_) => KnownTag::Seq,
            YamlValue::Null => KnownTag::Null,

            YamlValue::Glob(_) => KnownTag::Glob,
            YamlValue::Filesize(_) => KnownTag::Filesize,
            YamlValue::Duration(_) => KnownTag::Duration,
            YamlValue::Date(_) => KnownTag::Timestamp,
            YamlValue::Range(_) => KnownTag::Range,
            YamlValue::Closure(_) => KnownTag::Closure,
            YamlValue::Error(_) => KnownTag::Error,
            YamlValue::Binary(_) => KnownTag::Binary,
            YamlValue::CellPath(_) => KnownTag::CellPath,
        }
    }

    fn try_from_value(value: &'v Value, span: Span) -> Result<Self, ShellError> {
        Ok(match value {
            Value::Bool { val, .. } => YamlValue::Bool(*val),
            Value::Int { val, .. } => YamlValue::Int(*val),
            Value::Float { val, .. } => YamlValue::Float(*val),
            Value::String { val, .. } => YamlValue::Str(val.as_str()),
            Value::Glob { val, .. } => YamlValue::Glob(val.as_str()),
            Value::Filesize { val, .. } => YamlValue::Filesize(val.get()),
            Value::Duration { val, .. } => YamlValue::Duration(*val),
            Value::Date { val, .. } => YamlValue::Date(val),
            Value::Range { val, .. } => YamlValue::Range(val),
            Value::Record { val, .. } => {
                let mut values = Vec::with_capacity(val.len());
                for (k, v) in val.iter() {
                    let v = YamlValue::try_from_value(v, span)?;
                    values.push((k.as_str(), v));
                }
                YamlValue::Map(YamlMap(values))
            }
            Value::List { vals, .. } => {
                let mut values = Vec::with_capacity(vals.len());
                for val in vals.iter() {
                    let val = YamlValue::try_from_value(val, span)?;
                    values.push(val);
                }
                YamlValue::Seq(YamlSeq(values))
            }
            Value::Closure { val, .. } => YamlValue::Closure(val),
            Value::Error { error, .. } => YamlValue::Error(error),
            Value::Binary { val, .. } => YamlValue::Binary(val.as_slice()),
            Value::CellPath { val, .. } => YamlValue::CellPath(val),
            Value::Custom { val, .. } => {
                // TODO: implement structure style values here

                return Err(ShellError::from(SerializeError::UnsupportedCustomValue {
                    type_name: val.type_name(),
                    span,
                }));
            }
            Value::Nothing { .. } => YamlValue::Null,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::*;
    use indoc::*;
    use nu_protocol::*;
    use nu_test_support::prelude::*;
    use rstest::*;

    const SPAN: Span = Span::test_data();

    #[rstest]
    #[case::yaml_1_1(Spec::V1_1, "%YAML 1.1")]
    #[case::yaml_1_2(Spec::V1_2, "%YAML 1.2")]
    fn serialize_spec_controls_directive(
        #[case] spec: Spec,
        #[case] expected_directive: &str,
    ) -> Result {
        let value = 42.into_value(SPAN);
        let options = SerializeOptions::default()
            .with_spec(spec)
            .with_add_directives(true);
        let yaml = serialize(&value, SPAN, options)?;
        assert!(yaml.starts_with(expected_directive));
        assert_contains("%TAG ! tag:nushell.sh,2026:", yaml);
        Ok(())
    }

    #[rstest]
    #[case::without_directives(SerializeOptions::default(), false)]
    #[case::with_directives(SerializeOptions::default().with_add_directives(true), true)]
    fn serialize_add_directives_controls_preamble(
        #[case] options: SerializeOptions,
        #[case] has_directives: bool,
    ) -> Result {
        let value = 42.into_value(SPAN);
        let yaml = serialize(&value, SPAN, options)?;
        assert_eq!(yaml.starts_with("%YAML"), has_directives);
        if has_directives {
            assert_contains("%TAG ! tag:nushell.sh,2026:", yaml);
        } else {
            assert!(!yaml.lines().any(|line| line.starts_with("%TAG ")));
        }
        Ok(())
    }

    #[test]
    fn serialize_multiple_writes_document_stream() -> Result {
        let value = ["first", "second"].into_value(SPAN);
        let options = SerializeOptions::default().with_multiple(true);
        let yaml = serialize(&value, SPAN, options)?;
        assert_eq!(yaml.matches("---").count(), 1);

        let parse_options = ParseOptions::default().with_multiple(ParseMultiple::ForceList);
        let parsed = parse(yaml.as_str().into_spanned(SPAN), SPAN, parse_options)?;
        assert_eq!(parsed, value);
        Ok(())
    }

    #[test]
    fn serialize_multiple_and_directives_writes_each_document_with_preamble() -> Result {
        let value = ["first", "second"].into_value(SPAN);
        let options = SerializeOptions::default()
            .with_multiple(true)
            .with_add_directives(true)
            .with_spec(Spec::V1_1);
        let yaml = serialize(&value, SPAN, options)?;
        assert_eq!(yaml.matches("%YAML 1.1").count(), 2);
        assert_eq!(yaml.matches("%TAG ! tag:nushell.sh,2026:").count(), 2);
        assert_eq!(yaml.matches("---").count(), 2);
        assert_eq!(yaml.matches("...").count(), 2);
        Ok(())
    }

    #[rstest]
    #[case::null(
        SerializeOptions::default().with_non_roundtrip(NonRoundtrip::Null),
        "null"
    )]
    #[case::lossy(
        SerializeOptions::default().with_non_roundtrip(NonRoundtrip::Lossy {
            engine_state: Box::new(EngineState::new()),
        }),
        "!error"
    )]
    fn serialize_non_roundtrip_controls_lossy_values(
        #[case] options: SerializeOptions,
        #[case] expected: &str,
    ) -> Result {
        let value = ShellError::NushellFailed {
            msg: "test failure".into(),
        }
        .into_value(SPAN);
        let yaml = serialize(&value, SPAN, options)?;
        assert_contains(expected, yaml);
        Ok(())
    }

    #[test]
    fn serialize_indent_controls_nested_mapping_indent() -> Result {
        let value = test_record! {
            "outer" => test_record! {
                "inner" => 1,
            },
        };
        let options = SerializeOptions::default().with_indent(4);
        let yaml = serialize(&value, SPAN, options)?;
        assert_contains("\n    inner: 1", yaml);
        Ok(())
    }

    #[test]
    fn serialize_compact_list_indent_controls_nested_list_layout() -> Result {
        let value = test_record! {
            "containers" => [
                test_record! {
                    "env" => [
                        test_record! { "name" => "METHOD", "value" => "WATCH" },
                    ],
                },
            ],
        };
        let compact = serialize(
            &value,
            SPAN,
            SerializeOptions::default().with_list_indent_style(ListIndentStyle::Compact),
        )?;
        let expanded = serialize(
            &value,
            SPAN,
            SerializeOptions::default().with_list_indent_style(ListIndentStyle::Indented),
        )?;
        assert_ne!(compact, expanded);
        assert_contains("containers:\n- env:\n  - name: METHOD\n", compact);
        assert_contains("containers:\n  - env:\n      - name: METHOD\n", expanded);
        Ok(())
    }

    #[test]
    fn serialize_tagged_value_after_nested_map_keeps_map_context() -> Result {
        let value = test_record! {
            "nested" => test_record! { "inner" => Value::test_duration(5) },
            "size" => Value::test_filesize(1024),
        };
        let yaml = serialize(&value, SPAN, SerializeOptions::default())?;
        assert_contains("nested:\n  inner: !duration 5\n", yaml.as_str());
        assert_contains("size: !filesize 1024\n", yaml);
        Ok(())
    }

    #[test]
    fn serialize_tagged_list_items_inside_map_keep_sequence_context() -> Result {
        let value = test_record! {
            "items" => [
                Value::test_filesize(1024),
                test_record! { "inner" => Value::test_duration(5) },
                Value::test_duration(5),
            ],
        };
        let yaml = serialize(&value, SPAN, SerializeOptions::default())?;
        assert_contains("items:\n", yaml.as_str());
        assert_contains("- !filesize 1024\n", yaml.as_str());
        assert_contains("- inner: !duration 5\n", yaml.as_str());
        assert_contains("- !duration 5\n", yaml);
        Ok(())
    }

    #[rstest]
    #[case::auto(QuoteStyle::Auto, "hello")]
    #[case::single(QuoteStyle::Single, "'hello'")]
    #[case::double(QuoteStyle::Double, "\"hello\"")]
    fn serialize_quote_style_controls_string_quoting(
        #[case] quote_style: QuoteStyle,
        #[case] expected: &str,
    ) -> Result {
        let value = "hello".into_value(SPAN);
        let options = SerializeOptions::default().with_quote_style(quote_style);
        let yaml = serialize(&value, SPAN, options)?;
        assert_eq!(yaml.trim(), expected);
        Ok(())
    }

    #[test]
    fn serialize_quote_style_and_directives_overlap() -> Result {
        let value = test_record! { "message" => "hello" };
        let options = SerializeOptions::default()
            .with_add_directives(true)
            .with_quote_style(QuoteStyle::Double);
        let yaml = serialize(&value, SPAN, options)?;
        assert!(yaml.starts_with(indoc! {"
            %YAML 1.2
            %TAG ! tag:nushell.sh,2026:
            ---
        "}));
        assert_contains("message: \"hello\"", yaml);
        Ok(())
    }

    #[test]
    fn serialize_multiple_empty_list_writes_nothing() -> Result {
        let options = SerializeOptions::default().with_multiple(true);
        assert_eq!(serialize(&Value::test_list(vec![]), SPAN, options)?, "");
        Ok(())
    }

    #[test]
    fn serialize_all_local_tags_across_contexts() -> Result {
        use nu_protocol::ast::{Block, CellPath, PathMember};
        use nu_protocol::casing::Casing;
        use nu_protocol::engine::{Closure, StateWorkingSet};
        use std::{ops::Bound, sync::Arc};

        let mut engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let start = working_set.next_span_start();
        let source = b"{|x| $x + 1}";
        let _ = working_set.add_file("test.nu", source);
        let mut block = Block::new_with_capacity(0);
        block.span = Some(Span::new(start, start + source.len()));
        let block_id = working_set.add_block(Arc::new(block));
        engine_state.merge_delta(working_set.render())?;

        let closure = Value::closure(
            Closure {
                block_id,
                captures: vec![],
            },
            SPAN,
        );
        let error = ShellError::NushellFailed {
            msg: "test failure".into(),
        }
        .into_value(SPAN);
        let range = Range::new_int(Some(1), Some(3), Some(Bound::Included(5))).into_value(SPAN);
        let cell_path = Value::test_cell_path(CellPath {
            members: vec![PathMember::test_string("name", false, Casing::Sensitive)],
        });

        let roundtrippable = test_record! {
            "glob" => Value::test_glob("*.nu"),
            "size" => Value::test_filesize(1024),
            "dur" => Value::test_duration(5),
            "range" => range.clone(),
            "path" => cell_path.clone(),
            "list" => [
                Value::test_glob("src/*.rs"),
                Value::test_filesize(2048),
                Value::test_duration(10),
                range,
                cell_path,
                Value::test_list(vec![Value::test_duration(15)]),
            ],
        };

        let yaml = serialize(&roundtrippable, SPAN, SerializeOptions::default())?;
        assert_eq!(
            yaml,
            indoc! {r#"
                glob: !glob "*.nu"
                size: !filesize 1024
                dur: !duration 5
                range: !range 1..3..5
                path: !cell-path $.name
                list:
                - !glob src/*.rs
                - !filesize 2048
                - !duration 10
                - !range 1..3..5
                - !cell-path $.name
                - - !duration 15
            "#}
        );

        let parsed = parse(
            yaml.as_str().into_spanned(SPAN),
            SPAN,
            ParseOptions::default(),
        )?;
        assert_eq!(parsed, roundtrippable);

        let lossy_opts = SerializeOptions::default().with_non_roundtrip(NonRoundtrip::Lossy {
            engine_state: Box::new(engine_state),
        });
        let lossy_root = serialize(&closure, SPAN, lossy_opts.clone())?;
        assert_eq!(lossy_root, "!closure \"{|x| $x + 1}\"\n");

        let lossy_nested = serialize(
            &test_record! {
                "closure" => closure.clone(),
                "error" => error.clone(),
                "items" => [closure, error],
            },
            SPAN,
            lossy_opts,
        )?;
        assert_contains(
            "closure: !closure \"{|x| $x + 1}\"\n",
            lossy_nested.as_str(),
        );
        assert_contains("error: !error\n", lossy_nested.as_str());
        assert_contains("- !closure \"{|x| $x + 1}\"\n", lossy_nested.as_str());
        assert_contains("- !error\n", lossy_nested.as_str());

        Ok(())
    }

    #[test]
    fn serialize_core_tags_binary_and_timestamp_preserve_shorthand() -> Result {
        let bin = Value::test_binary([0, 1, 2, 3]);
        let ts = DateTime::UNIX_EPOCH.into_value(SPAN);

        let root_bin = serialize(&bin, SPAN, SerializeOptions::default())?;
        assert_eq!(root_bin, "!!binary AAECAw==\n");

        let root_ts = serialize(&ts, SPAN, SerializeOptions::default())?;
        assert_eq!(root_ts, "!!timestamp 1970-01-01T00:00:00Z\n");

        let structured = test_record! {
            "bin" => bin.clone(),
            "ts" => ts.clone(),
            "items" => [bin, ts],
        };
        let yaml = serialize(&structured, SPAN, SerializeOptions::default())?;
        assert_eq!(
            yaml,
            indoc! {"
                bin: !!binary AAECAw==
                ts: !!timestamp 1970-01-01T00:00:00Z
                items:
                - !!binary AAECAw==
                - !!timestamp 1970-01-01T00:00:00Z
            "}
        );

        let parsed = parse(
            yaml.as_str().into_spanned(SPAN),
            SPAN,
            ParseOptions::default(),
        )?;
        assert_eq!(parsed, structured);
        Ok(())
    }
}
