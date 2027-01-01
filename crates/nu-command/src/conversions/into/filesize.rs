use super::int::float_to_i64;
use nu_cmd_base::input_handler::{CellPathOnlyArgs, operate};
use nu_engine::command_prelude::*;
use nu_protocol::FilesizeUnitFormat;
use nu_utils::get_system_locale;
use num_format::{Grouping, Locale};

#[derive(Clone)]
pub struct IntoFilesize;

impl Command for IntoFilesize {
    fn name(&self) -> &str {
        "into filesize"
    }

    fn signature(&self) -> Signature {
        Signature::build("into filesize")
            .input_output_types(vec![
                (Type::Int, Type::Filesize),
                (Type::Number, Type::Filesize),
                (Type::String, Type::Filesize),
                (Type::Filesize, Type::Filesize),
                (Type::table(), Type::table()),
                (Type::record(), Type::record()),
                (
                    Type::List(Box::new(Type::Int)),
                    Type::List(Box::new(Type::Filesize)),
                ),
                (
                    Type::List(Box::new(Type::Number)),
                    Type::List(Box::new(Type::Filesize)),
                ),
                (
                    Type::List(Box::new(Type::String)),
                    Type::List(Box::new(Type::Filesize)),
                ),
                (
                    Type::List(Box::new(Type::Filesize)),
                    Type::List(Box::new(Type::Filesize)),
                ),
                // Catch all for heterogeneous lists.
                (
                    Type::List(Box::new(Type::Any)),
                    Type::List(Box::new(Type::Filesize)),
                ),
            ])
            .allow_variants_without_examples(true)
            .param(
                Flag::new("units")
                    .arg(SyntaxShape::String)
                    .desc("Interpret string units like G or GB as metric (default) or binary. Explicit units like GiB are always binary.")
                    .completion(Completion::new_list(&["metric", "binary"])),
            )
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "For a data structure input, convert data at the given cell paths.",
            )
            .category(Category::Conversions)
    }

    fn description(&self) -> &str {
        "Convert value to a filesize."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["convert", "number", "bytes"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let units = call
            .get_flag::<Spanned<String>>(engine_state, stack, "units")?
            .map(|units| match units.item.as_str() {
                "metric" => Ok(FilesizeUnitFormat::Metric),
                "binary" => Ok(FilesizeUnitFormat::Binary),
                _ => Err(ShellError::InvalidValue {
                    valid: "metric or binary".into(),
                    actual: units.item,
                    span: units.span,
                }),
            })
            .transpose()?;
        let cell_paths: Vec<CellPath> = call.rest(engine_state, stack, 0)?;
        let args = CellPathOnlyArgs::from(cell_paths);
        operate(
            move |input, _, span| action(input, units, span),
            args,
            input,
            call.head,
            engine_state.signals(),
        )
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Convert string to filesize in table.",
                example: r#"[[device size]; ["/dev/sda1" "200"] ["/dev/loop0" "50"]] | into filesize size"#,
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "device" => Value::test_string("/dev/sda1"),
                        "size" =>   Value::test_filesize(200),
                    }),
                    Value::test_record(record! {
                        "device" => Value::test_string("/dev/loop0"),
                        "size" =>   Value::test_filesize(50),
                    }),
                ])),
            },
            Example {
                description: "Convert string to filesize.",
                example: "'2' | into filesize",
                result: Some(Value::test_filesize(2)),
            },
            Example {
                description: "Convert float to filesize.",
                example: "8.3 | into filesize",
                result: Some(Value::test_filesize(8)),
            },
            Example {
                description: "Convert int to filesize.",
                example: "5 | into filesize",
                result: Some(Value::test_filesize(5)),
            },
            Example {
                description: "Convert file size to filesize.",
                example: "4KB | into filesize",
                result: Some(Value::test_filesize(4000)),
            },
            Example {
                description: "Convert string with unit to filesize.",
                example: "'-1KB' | into filesize",
                result: Some(Value::test_filesize(-1000)),
            },
            Example {
                description: "Read a tool's abbreviated G suffix as gibibytes.",
                example: "'10G' | into filesize --units binary",
                result: Some(Value::test_filesize(10_737_418_240_i64)),
            },
        ]
    }
}

fn action(input: &Value, units: Option<FilesizeUnitFormat>, span: Span) -> Value {
    let value_span = input.span();
    match input {
        Value::String { val, .. } => {
            match i64_from_string(val, value_span, units == Some(FilesizeUnitFormat::Binary)) {
                Ok(val) => Value::filesize(val, value_span),
                Err(error) => Value::error(error, value_span),
            }
        }
        _ if units.is_some() => Value::error(
            ShellError::OnlySupportsThisInputType {
                exp_input_type: "string with --units".into(),
                wrong_type: input.get_type().to_string(),
                dst_span: span,
                src_span: value_span,
            },
            span,
        ),
        Value::Filesize { .. } => input.clone(),
        Value::Int { val, .. } => Value::filesize(*val, value_span),
        Value::Float { val, .. } => match float_to_i64(*val) {
            Some(val) => Value::filesize(val, value_span),
            None => Value::error(
                ShellError::CantConvert {
                    to_type: "filesize".into(),
                    from_type: "float".into(),
                    span: value_span,
                    help: Some(
                        "the float is NaN, infinite, or outside the range of a filesize".into(),
                    ),
                },
                span,
            ),
        },
        Value::Nothing { .. } => Value::filesize(0, value_span),
        other => Value::error(
            ShellError::OnlySupportsThisInputType {
                exp_input_type: "string and int".into(),
                wrong_type: other.get_type().to_string(),
                dst_span: span,
                src_span: value_span,
            },
            span,
        ),
    }
}

fn i64_from_string(a_string: &str, span: Span, binary: bool) -> Result<i64, ShellError> {
    let locale = get_system_locale();
    let clean_string = a_string.trim();

    let (is_negative, unsigned_string) =
        if let Some(stripped_negative_string) = clean_string.strip_prefix('-') {
            (true, stripped_negative_string)
        } else if let Some(stripped_positive_string) = clean_string.strip_prefix('+') {
            if !stripped_positive_string.starts_with(|c: char| c.is_ascii_digit()) {
                return Err(string_convert_error(span));
            }
            (false, stripped_positive_string)
        } else {
            (false, clean_string)
        };

    let Some(byte_size) = parse_byte_size(unsigned_string, &locale, binary) else {
        return Err(string_convert_error(span));
    };

    i64_from_byte_size(byte_size, is_negative, span)
}

fn parse_byte_size(input: &str, locale: &Locale, binary: bool) -> Option<bytesize::ByteSize> {
    // Parse the locale's formatted representation, such as `1,234.5kB` in
    // en_US or `1.234,5kB` in de_DE. A grouping separator only counts as one
    // when it forms a valid group, so ambiguous strings like `425,1528kB` are
    // rejected instead of being silently rescaled.
    let mut normalized = match remove_grouping_separators(input, locale) {
        Some(ungrouped) => ungrouped.replace(locale.decimal(), "."),
        // A separator that doesn't form a group, like `.` in `3.50kB` under de_DE,
        // is nushell's own decimal point.
        None => input.to_owned(),
    };

    // Select the multiplier before parsing so fractional bytes aren't truncated
    // and integer inputs keep the exact arithmetic used by bytesize.
    if binary {
        let prefix = normalized.strip_suffix(['B', 'b']).unwrap_or(&normalized);
        if prefix.ends_with(|c: char| "KMGTPE".contains(c.to_ascii_uppercase())) {
            normalized.truncate(prefix.len());
            normalized.push_str("iB");
        }
    }
    let Some((whole, rest)) = normalized.split_once('.') else {
        return normalized.parse().ok();
    };
    // bytesize parses decimals through f64, which can round a valid size
    // beyond i64::MAX or an overflow back to i64::MIN. Multiply from the
    // least significant digit, keeping only the carry into whole bytes.
    let (digits, suffix) = rest.split_at(rest.find(|c: char| !c.is_ascii_digit())?);
    if (whole.is_empty() && digits.is_empty()) || !whole.bytes().all(|d| d.is_ascii_digit()) {
        return None;
    }
    let whole = if whole.is_empty() {
        0
    } else {
        whole.parse::<u64>().ok()?
    };
    let scale = 1_u64 * suffix.trim_start().parse::<bytesize::Unit>().ok()?;
    let fraction = digits.bytes().rev().fold(0_u128, |carry, d| {
        (carry + u128::from(d - b'0') * u128::from(scale)) / 10
    });
    let bytes = whole
        .checked_mul(scale)?
        .checked_add(u64::try_from(fraction).ok()?)?;
    Some(bytesize::ByteSize::b(bytes))
}

/// `input` without the thousands separators of `locale`, or `None` if it has one that doesn't
/// form a group, like `.` in `3.50` under de_DE.
pub(super) fn remove_grouping_separators(input: &str, locale: &Locale) -> Option<String> {
    let separator = locale.separator();
    if separator.is_empty() || !input.contains(separator) {
        return Some(input.to_owned());
    }

    let grouping = locale.grouping();
    let bytes = input.as_bytes();
    let mut valid_separators = Vec::new();

    for (index, _) in input.match_indices(separator) {
        // A separator with no digit after it sits before the unit; leave it
        // in the string instead of treating it as a group separator.
        let after = &bytes[index + separator.len()..];
        if after.first().is_none_or(|byte| !byte.is_ascii_digit()) {
            continue;
        }

        let digits_before = bytes[..index]
            .iter()
            .rev()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let digits_after = after
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();

        // A grouped number never starts with a lone `0`, so `0.500kB` keeps
        // its decimal point.
        if digits_before == 1 && bytes[index - 1] == b'0' {
            return None;
        }

        match grouping {
            Grouping::Posix => return Some(input.replace(separator, "")),
            Grouping::Standard => {
                if digits_before == 0 || digits_before > 3 || digits_after != 3 {
                    return None;
                }
            }
            Grouping::Indian => {
                // The last group holds three digits; every preceding group
                // holds two, except the leading group which may hold one or two.
                let is_last = !after[digits_after..].starts_with(separator.as_bytes());
                let valid =
                    digits_after == if is_last { 3 } else { 2 } && (1..=2).contains(&digits_before);
                if !valid {
                    return None;
                }
            }
        }
        valid_separators.push(index);
    }

    // Remove only the separators that passed the grouping check.
    let mut result = String::with_capacity(input.len());
    let mut last = 0;
    for index in valid_separators {
        result.push_str(&input[last..index]);
        last = index + separator.len();
    }
    result.push_str(&input[last..]);
    Some(result)
}

fn i64_from_byte_size(
    byte_size: bytesize::ByteSize,
    is_negative: bool,
    span: Span,
) -> Result<i64, ShellError> {
    // Apply the sign before checking the range so -8 EiB fits in i64.
    let bytes = i128::from(byte_size.as_u64());
    i64::try_from(if is_negative { -bytes } else { bytes }).map_err(|_| string_convert_error(span))
}

fn string_convert_error(span: Span) -> ShellError {
    ShellError::CantConvert {
        to_type: "filesize".into(),
        from_type: "string".into(),
        span,
        help: None,
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(IntoFilesize)
    }
}
