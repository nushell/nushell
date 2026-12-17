use core::fmt::Write;
use nu_engine::get_columns;
use nu_protocol::{Range, ShellError, Span, Value, engine::EngineState};
use nu_utils::{ObviousFloat, as_raw_string, escape_quote_string, needs_quoting};
use unicode_width::UnicodeWidthStr;

/// Configuration for converting Nushell [`Value`] to NUON data.
///
/// Use [`ToNuonConfig::default()`] to get started, then chain builder methods.
///
/// # Example
/// ```ignore
/// let config = ToNuonConfig::default()
///     .style(ToStyle::Spaces(2))
///     .raw_strings(true);
/// to_nuon(&engine_state, &value, config)?;
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ToNuonConfig {
    /// Formatting style (indentation)
    pub style: ToStyle,
    /// Optional span for error reporting
    pub span: Option<Span>,
    /// Serialize non-serializable types (like closures) as strings
    pub serialize_types: bool,
    /// Prefer raw string syntax (`r#'...'#`) when strings contain quotes or backslashes
    pub raw_strings: bool,
    /// Serialize list-of-records values as list-of-records instead of table syntax
    pub list_of_records: bool,
    /// Use commas to separate items. Defaults to `true`.
    /// When `false`, produces compact NUON without commas.
    pub use_commas: bool,
}

impl Default for ToNuonConfig {
    fn default() -> Self {
        Self {
            style: ToStyle::default(),
            span: None,
            serialize_types: false,
            raw_strings: false,
            list_of_records: false,
            use_commas: true,
        }
    }
}

impl ToNuonConfig {
    /// Set the formatting style
    pub fn style(mut self, style: ToStyle) -> Self {
        self.style = style;
        self
    }

    /// Set the span for error reporting
    pub fn span(mut self, span: Option<Span>) -> Self {
        self.span = span;
        self
    }

    /// Enable serialization of non-serializable types as strings
    pub fn serialize_types(mut self, serialize_types: bool) -> Self {
        self.serialize_types = serialize_types;
        self
    }

    /// Prefer raw string syntax when strings contain quotes or backslashes
    pub fn raw_strings(mut self, raw_strings: bool) -> Self {
        self.raw_strings = raw_strings;
        self
    }

    /// Serialize list-of-records values as list-of-records instead of table syntax
    pub fn list_of_records(mut self, list_of_records: bool) -> Self {
        self.list_of_records = list_of_records;
        self
    }

    pub fn use_commas(mut self, use_commas: bool) -> Self {
        self.use_commas = use_commas;
        self
    }
}

/// control the way Nushell [`Value`] is converted to NUON data
#[derive(Clone, Debug, Default)]
pub enum ToStyle {
    /// no extra indentation
    ///
    /// `{ a: 1, b: 2 }` will be converted to `{a: 1, b: 2}`
    #[default]
    Default,
    /// no white space at all
    ///
    /// `{ a: 1, b: 2 }` will be converted to `{a:1,b:2}`
    Raw,
    #[allow(clippy::tabs_in_doc_comments)]
    /// tabulation-based indentation
    ///
    /// using 2 as the variant value, `{ a: 1, b: 2 }` will be converted to
    /// ```text
    /// {
    /// 		a: 1,
    /// 		b: 2
    /// }
    /// ```
    Tabs(usize),
    /// space-based indentation
    ///
    /// using 3 as the variant value, `{ a: 1, b: 2 }` will be converted to
    /// ```text
    /// {
    ///    a: 1,
    ///    b: 2
    /// }
    /// ```
    Spaces(usize),
}

/// convert an actual Nushell [`Value`] to a raw string representation of the NUON data
///
// WARNING: please leave the following two trailing spaces, they matter for the documentation
// formatting
/// > **Note**
/// > a [`Span`] can be passed to [`to_nuon`] if there is context available to the caller, e.g. when
/// > using this function in a command implementation such as [`to nuon`](https://www.nushell.sh/commands/docs/to_nuon.html).
///
/// also see [`super::from_nuon`] for the inverse operation
///
/// # Example
/// ```ignore
/// use nuon::{to_nuon, ToNuonConfig, ToStyle};
///
/// let config = ToNuonConfig::default()
///     .style(ToStyle::Spaces(2))
///     .raw_strings(true);
/// let result = to_nuon(&engine_state, &value, config)?;
/// ```
#[derive(Clone, Copy, PartialEq, Eq)]
enum FormatStyle<'a> {
    Default,
    Raw,
    Indented(&'a str),
}

pub fn to_nuon(
    engine_state: &EngineState,
    input: &Value,
    config: ToNuonConfig,
) -> Result<String, ShellError> {
    let span = config.span.unwrap_or(Span::unknown());

    if matches!(config.style, ToStyle::Raw) && !config.use_commas {
        return Err(ShellError::IncompatibleParameters {
            left_message: "raw style with".into(),
            left_span: span,
            right_message: "`use_commas(false)` drops the separator `ToStyle::Raw` keeps, so the pair writes no separator at all".into(),
            right_span: span,
        });
    }

    let indent_buf;
    let style = match config.style {
        ToStyle::Default => FormatStyle::Default,
        ToStyle::Raw => FormatStyle::Raw,
        ToStyle::Tabs(t) => {
            indent_buf = "\t".repeat(t);
            FormatStyle::Indented(&indent_buf)
        }
        ToStyle::Spaces(s) => {
            indent_buf = " ".repeat(s);
            FormatStyle::Indented(&indent_buf)
        }
    };

    let res = value_to_string(
        engine_state,
        input,
        span,
        0,
        style,
        StringifyOptions {
            serialize_types: config.serialize_types,
            raw_strings: config.raw_strings,
            list_of_records: config.list_of_records,
            use_commas: config.use_commas,
        },
    )?;

    Ok(res)
}

#[derive(Clone, Copy)]
struct StringifyOptions {
    serialize_types: bool,
    raw_strings: bool,
    list_of_records: bool,
    use_commas: bool,
}

/// Converts a Nushell [`Value`] to its NUON string representation.
///
/// This function handles all value types and respects the formatting options
/// provided in [`StringifyOptions`]. The `use_commas` option controls whether
/// commas are included as separators in arrays, records, and table rows.
/// When `false`, produces more compact output while remaining valid NUON.
fn value_to_string(
    engine_state: &EngineState,
    v: &Value,
    span: Span,
    depth: usize,
    style: FormatStyle<'_>,
    options: StringifyOptions,
) -> Result<String, ShellError> {
    let (nl, sep, kv_sep) = get_true_separators(style);
    let idt = get_true_indentation(depth, style);
    let idt_po = get_true_indentation(depth + 1, style);
    let idt_pt = get_true_indentation(depth + 2, style);
    // Comma separator: either "," or "" (empty) based on use_commas option.
    // Using a single variable ensures consistent comma handling across all formatting paths.
    let c = if options.use_commas { "," } else { "" };

    match v {
        Value::Binary { val, .. } => {
            let mut s = String::with_capacity(2 * val.len());
            for byte in val.iter() {
                if write!(s, "{byte:02X}").is_err() {
                    return Err(ShellError::UnsupportedInput {
                        msg: "could not convert binary to string".into(),
                        input: "value originates from here".into(),
                        msg_span: span,
                        input_span: v.span(),
                    });
                }
            }
            Ok(format!("0x[{s}]"))
        }
        Value::Closure { val, .. } => {
            if options.serialize_types {
                Ok(quote_string(
                    &val.coerce_into_string(engine_state, span)?,
                    options.raw_strings,
                ))
            } else {
                Err(ShellError::UnsupportedInput {
                    msg: "closures are currently not deserializable (use --serialize to serialize as a string)".into(),
                    input: "value originates from here".into(),
                    msg_span: span,
                    input_span: v.span(),
                })
            }
        }
        Value::Bool { val, .. } => {
            if *val {
                Ok("true".to_string())
            } else {
                Ok("false".to_string())
            }
        }
        Value::CellPath { val, .. } => Ok(val.to_string()),
        Value::Custom { .. } => Err(ShellError::UnsupportedInput {
            msg: "custom values are currently not nuon-compatible".to_string(),
            input: "value originates from here".into(),
            msg_span: span,
            input_span: v.span(),
        }),
        // A date with a time zone keeps it, as RFC 9557 (`...-04:00[America/New_York]`).
        Value::Date { val, .. } if val.time_zone_name().is_some() => Ok(val.to_rfc9557()),
        Value::Date { val, .. } => Ok(val.to_rfc3339()),
        // FIXME: make durations use the shortest lossless representation.
        Value::Duration { val, .. } => Ok(format!("{}ns", *val)),
        // Propagate existing errors
        Value::Error { error, .. } => Err(*error.clone()),
        // FIXME: make filesizes use the shortest lossless representation.
        Value::Filesize { val, .. } => Ok(format!("{}b", val.get())),
        Value::Float { val, .. } => Ok(ObviousFloat(*val).to_string()),
        Value::Int { val, .. } => Ok(val.to_string()),
        // An empty container is `[]` or `{}` in every style. Under indentation, the newlines
        // that open and close a container would otherwise leave a blank line inside it.
        Value::List { vals, .. } if vals.is_empty() => Ok("[]".to_string()),
        Value::List { vals, .. } => {
            let headers = get_columns(vals);
            let is_table =
                !headers.is_empty() && vals.iter().all(|x| x.columns().eq(headers.iter()));

            if is_table && !options.list_of_records {
                // Table output
                let headers: Vec<String> = headers
                    .iter()
                    .map(|string| {
                        let string = if needs_quoting(string) {
                            &escape_quote_string(string)
                        } else {
                            string
                        };
                        format!("{idt}{string}")
                    })
                    .collect();

                let record_rows = |fmt_row: &dyn Fn(Vec<String>) -> String| {
                    vals.iter()
                        .filter_map(|val| {
                            let Value::Record { val, .. } = val else {
                                return None;
                            };
                            Some(
                                val.values()
                                    .map(|v| {
                                        value_to_string_without_quotes(
                                            engine_state,
                                            v,
                                            span,
                                            depth + 2,
                                            style,
                                            options,
                                        )
                                    })
                                    .collect::<Result<Vec<_>, _>>()
                                    .map(fmt_row),
                            )
                        })
                        .collect::<Result<Vec<_>, _>>()
                };

                if matches!(style, FormatStyle::Indented(_)) {
                    // Recompute headers without idt prefix for proper alignment
                    let col_names: Vec<String> = get_columns(vals)
                        .iter()
                        .map(|s| {
                            if needs_quoting(s) {
                                escape_quote_string(s)
                            } else {
                                s.clone()
                            }
                        })
                        .collect();

                    // Pre-render all cell values for column width computation
                    let num_cols = col_names.len();
                    let mut all_rows: Vec<Vec<String>> = Vec::new();
                    for val in vals {
                        let Value::Record { val, .. } = val else {
                            continue;
                        };
                        let row: Vec<String> = val
                            .values()
                            .map(|v| {
                                value_to_string_without_quotes(
                                    engine_state,
                                    v,
                                    span,
                                    depth + 2,
                                    style,
                                    options,
                                )
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        all_rows.push(row);
                    }

                    // Column widths = max of header and cell widths per column.
                    // Measured in terminal display width via unicode-width: double-width
                    // cells (e.g. CJK) count 2, zero-width combining marks count 0.
                    // The padding below fills each cell to that same display width, so
                    // the column lines up on the terminal; measuring in bytes made a
                    // column too wide whenever its longest cell had multi-byte characters.
                    let mut widths: Vec<usize> = col_names
                        .iter()
                        .map(|h| UnicodeWidthStr::width(h.as_str()))
                        .collect();
                    for row in &all_rows {
                        for (i, cell) in row.iter().enumerate() {
                            widths[i] = widths[i].max(UnicodeWidthStr::width(cell.as_str()));
                        }
                    }

                    // Per-cell trailing separator: comma (if enabled) plus padding to column
                    // width + 2 keeps columns aligned in both `--pretty` and
                    // `--pretty --no-commas` modes.
                    let pad_row = |items: &[String]| -> String {
                        let mut out = String::new();
                        for (i, item) in items.iter().enumerate() {
                            if i < num_cols - 1 {
                                // `{:<width$}` would pad by char count, which is not the
                                // display width for wide or zero-width cells, so pad by
                                // hand: fill the rendered cell up to its column's display
                                // width plus the separator and one breathing space.
                                let cell = format!("{item}{c}");
                                let missing = (widths[i] + 2)
                                    .saturating_sub(UnicodeWidthStr::width(cell.as_str()));
                                out.push_str(&cell);
                                for _ in 0..missing {
                                    out.push(' ');
                                }
                            } else {
                                out.push_str(item);
                            }
                        }
                        out
                    };

                    let header_row = format!("[{}];", pad_row(&col_names));
                    let value_rows: Vec<String> = all_rows
                        .iter()
                        .map(|row| format!("[{}]", pad_row(row)))
                        .collect();
                    let value_rows_str = value_rows.join(&format!("{c}{nl}{idt_po}"));

                    Ok(format!(
                        "[{nl}{idt_po}{header_row}{sep}{nl}{idt_po}{value_rows_str}{nl}{idt}]"
                    ))
                } else {
                    let headers_output = headers.join(&format!("{c}{sep}{nl}{idt_pt}"));

                    let table_output =
                        record_rows(&|row| row.join(&format!("{c}{sep}{nl}{idt_pt}")))?
                            .join(&format!("{nl}{idt_po}]{c}{sep}{nl}{idt_po}[{nl}{idt_pt}"));

                    Ok(format!(
                        "[{nl}{idt_po}[{nl}{idt_pt}{}{nl}{idt_po}];{sep}{nl}{idt_po}[{nl}{idt_pt}{}{nl}{idt_po}]{nl}{idt}]",
                        headers_output, table_output
                    ))
                }
            } else if is_table && options.list_of_records {
                let mut collection = vec![];
                let row_style = if style == FormatStyle::Raw {
                    FormatStyle::Raw
                } else {
                    FormatStyle::Default
                };

                for val in vals {
                    collection.push(format!(
                        "{idt_po}{}",
                        value_to_string_without_quotes(
                            engine_state,
                            val,
                            span,
                            depth + 1,
                            row_style,
                            options,
                        )?
                    ));
                }

                Ok(format!(
                    "[{nl}{}{nl}{idt}]",
                    collection.join(&format!("{c}{sep}{nl}"))
                ))
            } else {
                let mut collection = vec![];
                for val in vals {
                    collection.push(format!(
                        "{idt_po}{}",
                        value_to_string_without_quotes(
                            engine_state,
                            val,
                            span,
                            depth + 1,
                            style,
                            options,
                        )?
                    ));
                }
                Ok(format!(
                    "[{nl}{}{nl}{idt}]",
                    collection.join(&format!("{c}{sep}{nl}"))
                ))
            }
        }
        Value::Nothing { .. } => Ok("null".to_string()),
        Value::Range { val, .. } => match **val {
            Range::IntRange(range) => Ok(range.to_string()),
            Range::FloatRange(range) => Ok(range.to_string()),
        },
        Value::Record { val, .. } if val.is_empty() => Ok("{}".to_string()),
        Value::Record { val, .. } => {
            let mut collection = vec![];
            for (col, val) in &**val {
                let col = if needs_quoting(col) {
                    &escape_quote_string(col)
                } else {
                    col
                };
                collection.push(format!(
                    "{idt_po}{col}:{kv_sep}{}",
                    value_to_string_without_quotes(
                        engine_state,
                        val,
                        span,
                        depth + 1,
                        style,
                        options,
                    )?
                ));
            }
            Ok(format!(
                "{{{nl}{}{nl}{idt}}}",
                collection.join(&format!("{c}{sep}{nl}"))
            ))
        }
        // All strings outside data structures are quoted because they are in 'command position'
        // (could be mistaken for commands by the Nu parser)
        Value::String { val, .. } => Ok(quote_string(val, options.raw_strings)),
        Value::Glob { val, .. } => Ok(quote_string(val, options.raw_strings)),
    }
}

fn get_true_indentation(depth: usize, style: FormatStyle<'_>) -> String {
    match style {
        FormatStyle::Indented(i) => i.repeat(depth),
        FormatStyle::Default | FormatStyle::Raw => "".to_string(),
    }
}

/// Quote a string, using raw string syntax if `raw_strings` is true and the string
/// contains quotes or backslashes.
fn quote_string(s: &str, raw_strings: bool) -> String {
    if raw_strings && let Some(raw) = as_raw_string(s) {
        return raw;
    }
    escape_quote_string(s)
}

/// Converts the provided style into three types of separator:
/// - New line separators
/// - Inline separator
/// - Key-value separators inside Records
fn get_true_separators(style: FormatStyle<'_>) -> (String, String, String) {
    match style {
        FormatStyle::Raw => ("".to_string(), "".to_string(), "".to_string()),
        FormatStyle::Indented(_) => ("\n".to_string(), "".to_string(), " ".to_string()),
        FormatStyle::Default => ("".to_string(), " ".to_string(), " ".to_string()),
    }
}

fn value_to_string_without_quotes(
    engine_state: &EngineState,
    v: &Value,
    span: Span,
    depth: usize,
    style: FormatStyle<'_>,
    options: StringifyOptions,
) -> Result<String, ShellError> {
    match v {
        Value::String { val, .. } => Ok({
            if needs_quoting(val) {
                quote_string(val, options.raw_strings)
            } else {
                val.clone()
            }
        }),
        _ => value_to_string(engine_state, v, span, depth, style, options),
    }
}
