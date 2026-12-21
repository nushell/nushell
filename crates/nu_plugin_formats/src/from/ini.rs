use crate::FormatCmdsPlugin;

use nu_plugin::{EngineInterface, EvaluatedCall, SimplePluginCommand};
use nu_protocol::{
    Category, Example, LabeledError, Record, ShellError, Signature, Type, Value, record,
};

pub struct FromIni;

impl SimplePluginCommand for FromIni {
    type Plugin = FormatCmdsPlugin;

    fn name(&self) -> &str {
        "from ini"
    }

    fn description(&self) -> &str {
        "Parse text as .ini and create table."
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![(Type::String, Type::record())])
            .switch("no-quote", "Disable quote handling for values.", Some('q'))
            .switch(
                "no-escape",
                "Disable escape sequence handling for values.",
                Some('e'),
            )
            .switch(
                "indented-multiline-value",
                "Allow values to continue on indented lines.",
                Some('m'),
            )
            .switch(
                "preserve-key-leading-whitespace",
                "Preserve leading whitespace in keys.",
                Some('w'),
            )
            .category(Category::Formats)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        examples()
    }

    fn run(
        &self,
        _plugin: &FormatCmdsPlugin,
        _engine: &EngineInterface,
        call: &EvaluatedCall,
        input: &Value,
    ) -> Result<Value, LabeledError> {
        let span = input.span();
        let input_string = input.coerce_str()?;
        let head = call.head;
        let mut parse_option = ini::ParseOption::default();

        if call.has_flag("no-quote")? {
            parse_option.enabled_quote = false;
        }

        if call.has_flag("no-escape")? {
            parse_option.enabled_escape = false;
        }

        if call.has_flag("indented-multiline-value")? {
            parse_option.enabled_indented_mutiline_value = true;
        }

        if call.has_flag("preserve-key-leading-whitespace")? {
            parse_option.enabled_preserve_key_leading_whitespace = true;
        }

        let input_string = normalize_valueless_keys(
            &input_string,
            parse_option.enabled_indented_mutiline_value,
            parse_option.enabled_quote,
        );

        let ini_config: Result<ini::Ini, ini::ParseError> =
            ini::Ini::load_from_str_opt(&input_string, parse_option);
        match ini_config {
            Ok(config) => {
                let mut sections = Record::new();

                for (section, properties) in config.iter() {
                    let mut section_record = Record::new();

                    // section's key value pairs
                    for (key, value) in properties.iter() {
                        section_record.push(key, Value::string(value, span));
                    }

                    let section_record = Value::record(section_record, span);

                    // section
                    match section {
                        Some(section_name) => {
                            sections.push(section_name, section_record);
                        }
                        None => {
                            // Section (None) allows for key value pairs without a section
                            if !properties.is_empty() {
                                sections.push(String::new(), section_record);
                            }
                        }
                    }
                }

                // all sections with all its key value pairs
                Ok(Value::record(sections, span))
            }
            Err(err) => Err(ShellError::UnsupportedInput {
                msg: format!("Could not load ini: {err}"),
                input: "value originates from here".into(),
                msg_span: head,
                input_span: span,
            }
            .into()),
        }
    }
}

/// Appends `=` to bare key lines so rust-ini reads them as keys with an empty value.
/// Without it, rust-ini reads a bare line as the start of the next key's name (#9272).
fn normalize_valueless_keys(input: &str, indented_multiline_value: bool, quotes: bool) -> String {
    let mut normalized = String::with_capacity(input.len());
    // What the previous line left open: a quote char, or '\' for a trailing backslash.
    let mut carry: Option<char> = None;

    for segment in input.split_inclusive('\n') {
        let line = segment.trim_end();
        let trimmed = line.trim_start();
        let is_comment_or_section = trimmed.starts_with([';', '#', '[']);
        let is_indented_continuation = indented_multiline_value && line.starts_with([' ', '\t']);
        let is_bare_key = carry.is_none()
            && !trimmed.is_empty()
            && !is_comment_or_section
            && !is_indented_continuation
            && !line.contains(['=', ':']);
        normalized.push_str(line);
        if is_bare_key {
            normalized.push('=');
        }
        normalized.push_str(&segment[line.len()..]);

        carry = if carry.is_none() && is_comment_or_section {
            None
        } else {
            left_open(line, carry, quotes)
        };
    }

    normalized
}

/// Returns what `line` leaves open for the next line, given what the line before left open:
/// the quote char of an unclosed quoted value, '\' after a trailing backslash, or `None`.
fn left_open(line: &str, carry: Option<char>, quotes: bool) -> Option<char> {
    let (mut quote, text) = match carry {
        Some('\\') => (None, line),
        Some(q) => (Some(q), line),
        None => (None, line[line.find(['=', ':'])? + 1..].trim_start()),
    };
    // A quote opens only at the start of a value or right after a closing quote.
    let mut can_open = carry.is_none();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if chars.next().is_none() && quote.is_none() {
                    return Some('\\');
                }
            }
            c if Some(c) == quote => {
                quote = None;
                can_open = true;
                continue;
            }
            '"' | '\'' if quotes && quote.is_none() && can_open => quote = Some(c),
            _ => {}
        }
        can_open = false;
    }
    quote
}

pub fn examples() -> Vec<Example<'static>> {
    vec![
        Example {
            example: "'[foo]
a=1
b=2' | from ini",
            description: "Converts ini formatted string to record",
            result: Some(Value::test_record(record! {
                "foo" => Value::test_record(record! {
                    "a" =>  Value::test_string("1"),
                    "b" =>  Value::test_string("2"),
                }),
            })),
        },
        Example {
            example: "'[devel]
PgpFetch
Devel
DevelSuffixes = -git' | from ini",
            description: "Parse keys without values as empty strings",
            result: Some(Value::test_record(record! {
                "devel" => Value::test_record(record! {
                    "PgpFetch" => Value::test_string(""),
                    "Devel" => Value::test_string(""),
                    "DevelSuffixes" => Value::test_string("-git"),
                }),
            })),
        },
        Example {
            example: "'[start]
file=C:\\Windows\\System32\\xcopy.exe' | from ini --no-escape",
            description: "Disable escaping to keep backslashes literal",
            result: Some(Value::test_record(record! {
                "start" => Value::test_record(record! {
                    "file" => Value::test_string(r"C:\Windows\System32\xcopy.exe"),
                }),
            })),
        },
        Example {
            example: "'[foo]
bar=\"quoted\"' | from ini --no-quote",
            description: "Disable quote handling to keep quote characters",
            result: Some(Value::test_record(record! {
                "foo" => Value::test_record(record! {
                    "bar" => Value::test_string("\"quoted\""),
                }),
            })),
        },
        Example {
            example: "'[foo]
bar=line one
  line two' | from ini --indented-multiline-value",
            description: "Allow values to continue on indented lines",
            result: Some(Value::test_record(record! {
                "foo" => Value::test_record(record! {
                    "bar" => Value::test_string("line one\nline two"),
                }),
            })),
        },
        Example {
            example: "'[foo]
  key=value' | from ini --preserve-key-leading-whitespace",
            description: "Preserve leading whitespace in keys",
            result: Some(Value::test_record(record! {
                "foo" => Value::test_record(record! {
                    "  key" => Value::test_string("value"),
                }),
            })),
        },
    ]
}

#[test]
fn normalize_valueless_keys_preserves_comments_and_line_endings() {
    let input = "[devel]\r\nPgpFetch  \r\n; comment\r\n# another\r\nname: foo\r\nDevel = -git\r\n  continued\r\n";
    assert_eq!(
        normalize_valueless_keys(input, false, true),
        "[devel]\r\nPgpFetch=  \r\n; comment\r\n# another\r\nname: foo\r\nDevel = -git\r\n  continued=\r\n"
    );
    assert_eq!(
        normalize_valueless_keys(input, true, true),
        "[devel]\r\nPgpFetch=  \r\n; comment\r\n# another\r\nname: foo\r\nDevel = -git\r\n  continued\r\n"
    );
}

#[test]
fn normalize_valueless_keys_preserves_multiline_values() {
    let quoted = "[s]\na = \"line1\nline2\"\nb = 1\n";
    assert_eq!(normalize_valueless_keys(quoted, false, true), quoted);

    let single_quoted = "[s]\na = 'line1\nline2'\nb = 1\n";
    assert_eq!(
        normalize_valueless_keys(single_quoted, false, true),
        single_quoted
    );

    let continued = "[s]\na = foo \\\nbar\nb = 1\n";
    assert_eq!(normalize_valueless_keys(continued, false, true), continued);
}

#[test]
fn test_examples() -> Result<(), nu_protocol::ShellError> {
    use nu_plugin_test_support::PluginTest;

    PluginTest::new("formats", crate::FormatCmdsPlugin.into())?.test_command_examples(&FromIni)
}
