use nu_cmd_base::formats::to::delimited::merge_descriptors;
use nu_engine::command_prelude::*;
use nu_protocol::{Config, ast::PathMember, engine::named_flags::call_has_flag};
use std::collections::{HashMap, HashSet};
use unicode_width::UnicodeWidthStr;

#[derive(Clone)]
pub struct ToMd;

/// Defines how lists should be formatted in Markdown output
#[derive(Clone, Copy, Default, PartialEq)]
enum ListStyle {
    /// No list markers, just plain text separated by newlines
    None,
    /// Ordered list using "1. ", "2. ", etc.
    Ordered,
    /// Unordered list using "* " (default)
    #[default]
    Unordered,
}

impl ListStyle {
    const OPTIONS: &[&'static str] = &["ordered", "unordered", "none"];

    fn from_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "ordered" => Some(Self::Ordered),
            "unordered" => Some(Self::Unordered),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

struct ToMdOptions {
    pretty: bool,
    per_element: bool,
    center: Option<Vec<CellPath>>,
    escape_md: bool,
    escape_html: bool,
    list_style: ListStyle,
}

/// Special markdown element types that can be represented as single-field records
const SPECIAL_MARKDOWN_HEADERS: &[&str] = &["h1", "h2", "h3", "blockquote"];

/// Check if a record represents a special markdown element (h1, h2, h3, blockquote)
fn is_special_markdown_record(record: &nu_protocol::Record) -> bool {
    record.len() == 1
        && record.get_index(0).is_some_and(|(header, _)| {
            SPECIAL_MARKDOWN_HEADERS.contains(&header.to_ascii_lowercase().as_str())
        })
}

impl Command for ToMd {
    fn name(&self) -> &str {
        "to md"
    }

    fn signature(&self) -> Signature {
        Signature::build("to md")
            .input_output_types(vec![(Type::Any, Type::String)])
            .switch(
                "pretty",
                "Formats the Markdown table to vertically align items.",
                Some('p'),
            )
            .switch(
                "per-element",
                "Treat each row as markdown syntax element.",
                Some('e'),
            )
            .named(
                "center",
                SyntaxShape::List(Box::new(SyntaxShape::CellPath)),
                "Formats the Markdown table to center given columns.",
                Some('c'),
            )
            .switch(
                "escape-md",
                "Escapes Markdown special characters.",
                Some('m'),
            )
            .switch("escape-html", "Escapes HTML special characters.", Some('t'))
            .switch(
                "escape-all",
                "Escapes both Markdown and HTML special characters.",
                Some('a'),
            )
            .named(
                "list",
                SyntaxShape::String,
                "Format lists as 'ordered' (1. 2. 3.), 'unordered' (* * *), or 'none'. Default: unordered.",
                Some('l'),
            )
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Convert table into simple Markdown."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Outputs an MD string representing the contents of this table.",
                example: "[[foo bar]; [1 2]] | to md",
                result: Some(Value::test_string(
                    "| foo | bar |\n| --- | --- |\n| 1 | 2 |",
                )),
            },
            Example {
                description: "Optionally, output a formatted markdown string.",
                example: "[[foo bar]; [1 2]] | to md --pretty",
                result: Some(Value::test_string(
                    "| foo | bar |\n| --- | --- |\n| 1   | 2   |",
                )),
            },
            Example {
                description: "Treat each row as a markdown element.",
                example: r#"[{"H1": "Welcome to Nushell" } [[foo bar]; [1 2]]] | to md --per-element --pretty"#,
                result: Some(Value::test_string(
                    "# Welcome to Nushell\n| foo | bar |\n| --- | --- |\n| 1   | 2   |",
                )),
            },
            Example {
                description: "Render a list (unordered by default).",
                example: "[0 1 2] | to md",
                result: Some(Value::test_string("* 0\n* 1\n* 2")),
            },
            Example {
                description: "Separate list into markdown tables.",
                example: "[ {foo: 1, bar: 2} {foo: 3, bar: 4} {foo: 5}] | to md --per-element",
                result: Some(Value::test_string(
                    "| foo | bar |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n\n| foo |\n| --- |\n| 5 |",
                )),
            },
            Example {
                description: "Center a column of a markdown table.",
                example: "[ {foo: 1, bar: 2} {foo: 3, bar: 4}] | to md --pretty --center [bar]",
                result: Some(Value::test_string(
                    "| foo | bar |\n| --- |:---:|\n| 1   |  2  |\n| 3   |  4  |",
                )),
            },
            Example {
                description: "Escape markdown special characters.",
                example: r#"[ {foo: "_1_", bar: "\# 2"} {foo: "[3]", bar: "4|5"}] | to md --escape-md"#,
                result: Some(Value::test_string(
                    "| foo | bar |\n| --- | --- |\n| \\_1\\_ | \\# 2 |\n| \\[3\\] | 4\\|5 |",
                )),
            },
            Example {
                description: "Escape html special characters.",
                example: r#"[ {a: p, b: "<p>Welcome to nushell</p>"}] | to md --escape-html"#,
                result: Some(Value::test_string(
                    "| a | b |\n| --- | --- |\n| p | &lt;p&gt;Welcome to nushell&lt;&#x2f;p&gt; |",
                )),
            },
            Example {
                description: "Render a list as an ordered markdown list.",
                example: "[one two three] | to md --list ordered",
                result: Some(Value::test_string("1. one\n2. two\n3. three")),
            },
            Example {
                description: "Render a list without markers.",
                example: "[one two three] | to md --list none",
                result: Some(Value::test_string("one\ntwo\nthree")),
            },
        ]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run(working_set.permanent(), stack, call, input)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;

        let pretty = call_has_flag(call, stack, self, "pretty")?;
        let per_element = call_has_flag(call, stack, self, "per-element")?;
        let escape_md = call_has_flag(call, stack, self, "escape-md")?;
        let escape_html = call_has_flag(call, stack, self, "escape-html")?;
        let escape_both = call_has_flag(call, stack, self, "escape-all")?;
        let center: Option<Vec<CellPath>> = call.get_flag(engine_state, stack, "center")?;
        let list_style_str: Option<Spanned<String>> = call.get_flag(engine_state, stack, "list")?;

        let list_style = match &list_style_str {
            Some(spanned) => {
                ListStyle::from_str(&spanned.item).ok_or_else(|| ShellError::InvalidValue {
                    valid: format!("one of {}", ListStyle::OPTIONS.join(", ")),
                    actual: spanned.item.clone(),
                    span: spanned.span,
                })?
            }
            None => ListStyle::default(),
        };

        let config = stack.get_config(engine_state);

        to_md(
            input,
            ToMdOptions {
                pretty,
                per_element,
                center,
                escape_md: escape_md || escape_both,
                escape_html: escape_html || escape_both,
                list_style,
            },
            &config,
            head,
        )
    }
}

fn to_md(
    mut input: PipelineData,
    options: ToMdOptions,
    config: &Config,
    head: Span,
) -> Result<PipelineData, ShellError> {
    // text/markdown became a valid mimetype with rfc7763
    let metadata = Some(
        input
            .take_metadata()
            .unwrap_or_default()
            .with_content_type(Some("text/markdown".into())),
    );

    // Collect input to check if it's a simple list (no records/tables)
    let values = input.into_iter().collect_values()?;

    // Check if input is a simple list (no records, lists, or tables)
    // Tables in nushell can be represented as List of Records or List of Lists
    let is_simple_list = !values
        .iter()
        .any(|v| matches!(v, Value::Record { .. } | Value::List { .. }));

    // For simple lists, use list_style formatting
    if is_simple_list {
        let result = values
            .into_iter()
            .enumerate()
            .map(|(idx, val)| {
                format_list_item(
                    val,
                    idx,
                    options.list_style,
                    options.escape_md,
                    options.escape_html,
                    config,
                )
            })
            .collect::<Vec<String>>()
            .join("")
            .trim()
            .to_string();
        return Ok(Value::string(result, head).into_pipeline_data_with_metadata(metadata));
    }

    // With --per-element each run of rows with the same shape gets its own
    // table. Otherwise everything goes in one table, so the rows keep their
    // input order even when some of them are missing columns.
    if options.per_element || values.len() == 1 {
        let groups = if options.per_element {
            group_by(values, config)
        } else {
            vec![values]
        };
        return Ok(Value::string(
            groups
                .into_iter()
                .scan(0usize, |list_idx, mut group| {
                    if group.len() > 1 {
                        return Some(format!(
                            "{}\n\n",
                            table(
                                Value::list(group, head).into_pipeline_data(),
                                options.pretty,
                                &options.center,
                                options.escape_md,
                                options.escape_html,
                                config
                            )
                        ));
                    }
                    let val = group.pop().unwrap_or_else(|| Value::nothing(head));
                    Some(match &val {
                        Value::List { .. } => {
                            format!(
                                "{}\n\n",
                                table(
                                    val.into_pipeline_data(),
                                    options.pretty,
                                    &options.center,
                                    options.escape_md,
                                    options.escape_html,
                                    config
                                )
                            )
                        }
                        // For records, check if it's a special markdown element (h1, h2, etc.)
                        Value::Record { val: record, .. } => {
                            if is_special_markdown_record(record) {
                                // Special markdown elements use fragment() directly
                                fragment(
                                    val,
                                    options.pretty,
                                    &options.center,
                                    options.escape_md,
                                    options.escape_html,
                                    config,
                                )
                            } else {
                                // Regular records are rendered as tables
                                format!(
                                    "{}\n\n",
                                    fragment(
                                        val,
                                        options.pretty,
                                        &options.center,
                                        options.escape_md,
                                        options.escape_html,
                                        config
                                    )
                                )
                            }
                        }
                        _ => {
                            let result = format_list_item(
                                val,
                                *list_idx,
                                options.list_style,
                                options.escape_md,
                                options.escape_html,
                                config,
                            );
                            *list_idx += 1;
                            result
                        }
                    })
                })
                .collect::<Vec<String>>()
                .join("")
                .trim(),
            head,
        )
        .into_pipeline_data_with_metadata(metadata));
    }
    Ok(Value::string(
        table(
            Value::list(values, head).into_pipeline_data(),
            options.pretty,
            &options.center,
            options.escape_md,
            options.escape_html,
            config,
        ),
        head,
    )
    .into_pipeline_data_with_metadata(metadata))
}

/// Formats a single list item with the appropriate list marker based on list_style
fn format_list_item(
    input: Value,
    index: usize,
    list_style: ListStyle,
    escape_md: bool,
    escape_html: bool,
    config: &Config,
) -> String {
    let value_string = input.to_expanded_string("|", config);
    let escaped = escape_value(value_string, escape_md, escape_html, false);

    let mut item = match list_style {
        ListStyle::Ordered => format!("{}. ", index + 1),
        ListStyle::Unordered => String::from("* "),
        ListStyle::None => return format!("{escaped}\n"),
    };
    // Continuation blocks must start under the first character after the marker.
    let indent = item.len();
    let mut lines = escaped
        .split("\r\n")
        .flat_map(|line| line.split(['\r', '\n']));
    item.push_str(lines.next().unwrap_or_default());
    for line in lines {
        item.push('\n');
        if !line.is_empty() {
            item.extend(std::iter::repeat_n(' ', indent));
            item.push_str(line);
        }
    }
    item.push('\n');
    item
}

fn escape_markdown_characters(input: String, escape_md: bool, for_table: bool) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        // A line break would end the table row, so write it as an HTML break instead
        if for_table && matches!(ch, '\r' | '\n') {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            output.push_str("<br>");
            continue;
        }

        let must_escape = match ch {
            '\\' => true,
            '|' if for_table => true,
            '`' | '*' | '_' | '{' | '}' | '[' | ']' | '(' | ')' | '<' | '>' | '#' | '+' | '-'
            | '.' | '!'
                if escape_md =>
            {
                true
            }
            _ => false,
        };

        if must_escape {
            output.push('\\');
        }
        output.push(ch);
    }
    output
}

/// Escapes a value string with optional HTML and Markdown escaping
fn escape_value(value: String, escape_md: bool, escape_html: bool, for_table: bool) -> String {
    escape_markdown_characters(
        if escape_html {
            v_htmlescape::escape_fmt(&value).to_string()
        } else {
            value
        },
        escape_md,
        for_table,
    )
}

fn fragment(
    input: Value,
    pretty: bool,
    center: &Option<Vec<CellPath>>,
    escape_md: bool,
    escape_html: bool,
    config: &Config,
) -> String {
    let mut out = String::new();

    if let Value::Record { val, .. } = &input {
        match val.get_index(0) {
            Some((header, data)) if is_special_markdown_record(val) => {
                // SAFETY: is_special_markdown_record already validated the header matches one of these
                let markup = match header.to_ascii_lowercase().as_ref() {
                    "h1" => "# ",
                    "h2" => "## ",
                    "h3" => "### ",
                    "blockquote" => "> ",
                    _ => "> ", // Fallback for any future validated headers not yet listed explicitly
                };

                let value_string = data.to_expanded_string("|", config);
                let escaped = escape_value(value_string, escape_md, escape_html, false);
                if markup == "> " && escaped.contains(['\n', '\r']) {
                    // Blank lines also need a marker to keep the next paragraph in the quote.
                    // Markdown also treats a lone CR as a line break.
                    for line in escaped.lines().flat_map(|line| line.split('\r')) {
                        out.push('>');
                        if !line.is_empty() {
                            out.push(' ');
                            out.push_str(line);
                        }
                        out.push('\n');
                    }
                    return out;
                }
                out.push_str(markup);
                // Keep internal breaks in the heading, but avoid adding a
                // trailing <br> for the final newline of a file.
                let text = escaped.trim_end_matches(['\r', '\n']);
                if text.contains(['\n', '\r']) {
                    out.push_str(&text.replace("\r\n", "<br>").replace(['\r', '\n'], "<br>"));
                } else {
                    out.push_str(text);
                }
            }
            _ => {
                out = table(
                    input.into_pipeline_data(),
                    pretty,
                    center,
                    escape_md,
                    escape_html,
                    config,
                )
            }
        }
    } else {
        let value_string = input.to_expanded_string("|", config);
        out = escape_value(value_string, escape_md, escape_html, false);
    }

    out.push('\n');
    out
}

fn collect_headers(headers: &[String], escape_md: bool) -> (Vec<String>, Vec<usize>) {
    let mut escaped_headers: Vec<String> = Vec::new();
    let mut column_widths: Vec<usize> = Vec::new();

    for header in headers {
        let escaped_header_string = escape_markdown_characters(
            v_htmlescape::escape_fmt(header).to_string(),
            escape_md,
            true,
        );
        column_widths.push(escaped_header_string.width());
        escaped_headers.push(escaped_header_string);
    }

    (escaped_headers, column_widths)
}

fn table(
    input: PipelineData,
    pretty: bool,
    center: &Option<Vec<CellPath>>,
    escape_md: bool,
    escape_html: bool,
    config: &Config,
) -> String {
    let vec_of_values = input
        .into_iter()
        .flat_map(|val| match val {
            Value::List { vals, .. } => vals.into_owned(),
            other => vec![other],
        })
        .collect::<Vec<Value>>();
    let mut headers = merge_descriptors(&vec_of_values);

    // Put an empty column name where it sits in its own record. Every column
    // before it in that record is already in `headers`, so the index fits.
    // `merge_descriptors` omits empty names, so stopping at the first match
    // keeps the first empty column's position.
    for value in &vec_of_values {
        if let Value::Record { val, .. } = value
            && let Some(index) = val.columns().position(|column| column.is_empty())
        {
            headers.insert(index, String::new());
            break;
        }
    }

    let (escaped_headers, mut column_widths) = collect_headers(&headers, escape_md);

    let mut escaped_rows: Vec<Vec<String>> = Vec::with_capacity(vec_of_values.len());

    for row in vec_of_values {
        let escaped_row = match row {
            Value::Record { val: row, .. } => {
                let mut escaped_row = Vec::with_capacity(headers.len());
                // A row whose columns are exactly `headers` lines up by position.
                // Any other row is looked up by name, where a repeated column
                // keeps its last value like `Record::get` does.
                let by_name: Option<HashMap<&str, &Value>> = (!row.columns().eq(&headers))
                    .then(|| row.iter().map(|(k, v)| (k.as_str(), v)).collect());
                for (i, header) in headers.iter().enumerate() {
                    let val = match &by_name {
                        Some(map) => map.get(header.as_str()).copied(),
                        None => row.get_index(i).map(|(_, v)| v),
                    };
                    let value_string = val
                        .map(|v| v.to_expanded_string(", ", config))
                        .unwrap_or_default();
                    let escaped_string = escape_markdown_characters(
                        if escape_html {
                            v_htmlescape::escape_fmt(&value_string).to_string()
                        } else {
                            value_string
                        },
                        escape_md,
                        true,
                    );

                    let new_column_width = escaped_string.width();
                    escaped_row.push(escaped_string);

                    if column_widths[i] < new_column_width {
                        column_widths[i] = new_column_width;
                    }
                    if column_widths[i] < 3 {
                        column_widths[i] = 3;
                    }
                }
                escaped_row
            }
            p => {
                let value_string = escape_value(
                    p.to_abbreviated_string(config),
                    escape_md,
                    escape_html,
                    true,
                );
                vec![value_string]
            }
        };

        escaped_rows.push(escaped_row);
    }

    if (column_widths.is_empty() || column_widths.iter().all(|x| *x == 0))
        && escaped_rows.is_empty()
    {
        String::from("")
    } else {
        get_output_string(
            &headers,
            &escaped_headers,
            &escaped_rows,
            &column_widths,
            pretty,
            center,
        )
        .trim()
        .to_string()
    }
}

#[derive(PartialEq)]
enum GroupKey {
    Columns(Vec<String>),
    Value(String),
}

/// Splits the values into runs of consecutive values with the same shape,
/// so the output keeps the input order.
fn group_by(values: Vec<Value>, config: &Config) -> Vec<Vec<Value>> {
    let mut groups: Vec<Vec<Value>> = Vec::new();
    let mut last_key = None;
    for val in values {
        let key = match &val {
            Value::Record { val: record, .. } => {
                GroupKey::Columns(record.columns().cloned().collect())
            }
            other => GroupKey::Value(other.to_expanded_string(",", config)),
        };
        match groups.last_mut() {
            Some(group) if last_key.as_ref() == Some(&key) => group.push(val),
            _ => groups.push(vec![val]),
        }
        last_key = Some(key);
    }
    groups
}

fn get_output_string(
    column_names: &[String],
    headers: &[String],
    rows: &[Vec<String>],
    column_widths: &[usize],
    pretty: bool,
    center: &Option<Vec<CellPath>>,
) -> String {
    let mut output_string = String::new();

    let mut to_center: HashSet<String> = HashSet::new();
    if let Some(center_vec) = center.as_ref() {
        for cell_path in center_vec {
            if let Some(PathMember::String { val, .. }) = cell_path
                .members
                .iter()
                .find(|member| matches!(member, PathMember::String { .. }))
            {
                to_center.insert(val.clone());
            }
        }
    }

    if !headers.is_empty() {
        output_string.push('|');

        for i in 0..headers.len() {
            output_string.push(' ');
            if pretty {
                if center.is_some() && to_center.contains(&column_names[i]) {
                    output_string.push_str(&get_centered_string(
                        headers[i].clone(),
                        column_widths[i],
                        ' ',
                    ));
                } else {
                    output_string.push_str(&get_padded_string(
                        headers[i].clone(),
                        column_widths[i],
                        ' ',
                    ));
                }
            } else {
                output_string.push_str(&headers[i]);
            }

            output_string.push_str(" |");
        }

        output_string.push_str("\n|");

        for i in 0..headers.len() {
            let centered_column = center.is_some() && to_center.contains(&column_names[i]);
            let border_char = if centered_column { ':' } else { ' ' };
            if pretty {
                output_string.push(border_char);
                output_string.push_str(&get_padded_string(
                    String::from("-"),
                    column_widths[i],
                    '-',
                ));
                output_string.push(border_char);
            } else if centered_column {
                output_string.push_str(":---:");
            } else {
                output_string.push_str(" --- ");
            }

            output_string.push('|');
        }

        output_string.push('\n');
    }

    for row in rows {
        if !headers.is_empty() {
            output_string.push('|');
        }

        for i in 0..row.len() {
            if !headers.is_empty() {
                output_string.push(' ');
            }

            if pretty && column_widths.get(i).is_some() {
                if center.is_some() && to_center.contains(&column_names[i]) {
                    output_string.push_str(&get_centered_string(
                        row[i].clone(),
                        column_widths[i],
                        ' ',
                    ));
                } else {
                    output_string.push_str(&get_padded_string(
                        row[i].clone(),
                        column_widths[i],
                        ' ',
                    ));
                }
            } else {
                output_string.push_str(&row[i]);
            }

            if !headers.is_empty() {
                output_string.push_str(" |");
            }
        }

        output_string.push('\n');
    }

    output_string
}

fn get_centered_string(text: String, desired_length: usize, padding_character: char) -> String {
    let width = text.width();
    let total_padding = desired_length.saturating_sub(width);

    let repeat_left = total_padding / 2;
    let repeat_right = total_padding - repeat_left;

    format!(
        "{}{}{}",
        padding_character.to_string().repeat(repeat_left),
        text,
        padding_character.to_string().repeat(repeat_right)
    )
}

fn get_padded_string(text: String, desired_length: usize, padding_character: char) -> String {
    let width = text.width();
    let repeat_length = desired_length.saturating_sub(width);

    format!(
        "{}{}",
        text,
        padding_character.to_string().repeat(repeat_length)
    )
}

#[cfg(test)]
mod tests {
    use crate::{Get, Metadata};

    use super::*;
    use nu_cmd_lang::eval_pipeline_without_terminal_expression;
    use nu_protocol::{Config, IntoPipelineData, Value, casing::Casing, record};

    fn one(string: &str) -> String {
        string
            .lines()
            .skip(1)
            .map(|line| line.trim())
            .collect::<Vec<&str>>()
            .join("\n")
            .trim_end()
            .to_string()
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(ToMd)
    }

    #[test]
    fn render_table_pretty_aligns_wide_characters() {
        // Regression: --pretty padded cells by UTF-8 byte length, so CJK text
        // (2 display columns per char, 3 bytes per char) misaligned the borders.
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "a" => Value::test_string("你好"),
                "b" => Value::test_string("z"),
            }),
            Value::test_record(record! {
                // An emoji presentation sequence: display width 2 but six
                // UTF-8 bytes. This exposes byte-length padding in
                // get_padded_string.
                "a" => Value::test_string("❤️"),
                "b" => Value::test_string("y"),
            }),
            Value::test_record(record! {
                "a" => Value::test_string("x"),
                "b" => Value::test_string("long"),
            }),
        ]);

        let out = table(
            value.into_pipeline_data(),
            true,
            &None,
            false,
            false,
            &Config::default(),
        );

        // The exact rendering below pins every border position.
        assert_eq!(
            out,
            one("
            | a    | b    |
            | ---- | ---- |
            | 你好 | z    |
            | ❤️   | y    |
            | x    | long |
            ")
        );
    }

    #[test]
    fn render_h1() {
        let value = Value::test_record(record! {
            "H1" => Value::test_string("Ecuador"),
        });

        assert_eq!(
            fragment(value, false, &None, false, false, &Config::default()),
            "# Ecuador\n"
        );
    }

    #[test]
    fn render_h2() {
        let value = Value::test_record(record! {
            "H2" => Value::test_string("Ecuador"),
        });

        assert_eq!(
            fragment(value, false, &None, false, false, &Config::default()),
            "## Ecuador\n"
        );
    }

    #[test]
    fn render_h3() {
        let value = Value::test_record(record! {
            "H3" => Value::test_string("Ecuador"),
        });

        assert_eq!(
            fragment(value, false, &None, false, false, &Config::default()),
            "### Ecuador\n"
        );
    }

    #[test]
    fn render_blockquote() {
        let value = Value::test_record(record! {
            "BLOCKQUOTE" => Value::test_string("Ecuador"),
        });

        assert_eq!(
            fragment(value, false, &None, false, false, &Config::default()),
            "> Ecuador\n"
        );
    }

    #[test]
    fn render_table() {
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "country" => Value::test_string("Ecuador"),
            }),
            Value::test_record(record! {
                "country" => Value::test_string("New Zealand"),
            }),
            Value::test_record(record! {
                "country" => Value::test_string("USA"),
            }),
        ]);

        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                false,
                &None,
                false,
                false,
                &Config::default()
            ),
            one("
            | country |
            | --- |
            | Ecuador |
            | New Zealand |
            | USA |
            ")
        );

        assert_eq!(
            table(
                value.into_pipeline_data(),
                true,
                &None,
                false,
                false,
                &Config::default()
            ),
            one("
            | country     |
            | ----------- |
            | Ecuador     |
            | New Zealand |
            | USA         |
            ")
        );
    }

    #[test]
    fn test_empty_column_header() {
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "" => Value::test_string("1"),
                "foo" => Value::test_string("2"),
            }),
            Value::test_record(record! {
                "" => Value::test_string("3"),
                "foo" => Value::test_string("4"),
            }),
        ]);

        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                false,
                &None,
                false,
                false,
                &Config::default()
            ),
            one("
            |  | foo |
            | --- | --- |
            | 1 | 2 |
            | 3 | 4 |
            ")
        );
    }

    #[test]
    fn test_empty_row_value() {
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "foo" => Value::test_string("1"),
                "bar" => Value::test_string("2"),
            }),
            Value::test_record(record! {
                "foo" => Value::test_string("3"),
                "bar" => Value::test_string("4"),
            }),
            Value::test_record(record! {
                "foo" => Value::test_string("5"),
                "bar" => Value::test_string(""),
            }),
        ]);

        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                false,
                &None,
                false,
                false,
                &Config::default()
            ),
            one("
            | foo | bar |
            | --- | --- |
            | 1 | 2 |
            | 3 | 4 |
            | 5 |  |
            ")
        );
    }

    #[test]
    fn test_center_column() {
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "foo" => Value::test_string("1"),
                "bar" => Value::test_string("2"),
            }),
            Value::test_record(record! {
                "foo" => Value::test_string("3"),
                "bar" => Value::test_string("4"),
            }),
            Value::test_record(record! {
                "foo" => Value::test_string("5"),
                "bar" => Value::test_string("6"),
            }),
        ]);

        let center_columns = Value::test_list(vec![Value::test_cell_path(CellPath {
            members: vec![PathMember::test_string("bar", false, Casing::Sensitive)],
        })]);

        let cell_path: Vec<CellPath> = center_columns
            .into_list()
            .unwrap()
            .into_iter()
            .map(|v| v.into_cell_path().unwrap())
            .collect();

        let center: Option<Vec<CellPath>> = Some(cell_path);

        // With pretty
        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                true,
                &center,
                false,
                false,
                &Config::default()
            ),
            one("
            | foo | bar |
            | --- |:---:|
            | 1   |  2  |
            | 3   |  4  |
            | 5   |  6  |
            ")
        );

        // Without pretty
        assert_eq!(
            table(
                value.into_pipeline_data(),
                false,
                &center,
                false,
                false,
                &Config::default()
            ),
            one("
            | foo | bar |
            | --- |:---:|
            | 1 | 2 |
            | 3 | 4 |
            | 5 | 6 |
            ")
        );
    }

    #[test]
    fn test_empty_center_column() {
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "foo" => Value::test_string("1"),
                "bar" => Value::test_string("2"),
            }),
            Value::test_record(record! {
                "foo" => Value::test_string("3"),
                "bar" => Value::test_string("4"),
            }),
            Value::test_record(record! {
                "foo" => Value::test_string("5"),
                "bar" => Value::test_string("6"),
            }),
        ]);

        let center: Option<Vec<CellPath>> = Some(vec![]);

        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                true,
                &center,
                false,
                false,
                &Config::default()
            ),
            one("
            | foo | bar |
            | --- | --- |
            | 1   | 2   |
            | 3   | 4   |
            | 5   | 6   |
            ")
        );
    }

    #[test]
    fn test_center_multiple_columns() {
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "command" => Value::test_string("ls"),
                "input" => Value::test_string("."),
                "output" => Value::test_string("file.txt"),
            }),
            Value::test_record(record! {
                "command" => Value::test_string("echo"),
                "input" => Value::test_string("'hi'"),
                "output" => Value::test_string("hi"),
            }),
            Value::test_record(record! {
                "command" => Value::test_string("cp"),
                "input" => Value::test_string("a.txt"),
                "output" => Value::test_string("b.txt"),
            }),
        ]);

        let center_columns = Value::test_list(vec![
            Value::test_cell_path(CellPath {
                members: vec![PathMember::test_string("command", false, Casing::Sensitive)],
            }),
            Value::test_cell_path(CellPath {
                members: vec![PathMember::test_string("output", false, Casing::Sensitive)],
            }),
        ]);

        let cell_path: Vec<CellPath> = center_columns
            .into_list()
            .unwrap()
            .into_iter()
            .map(|v| v.into_cell_path().unwrap())
            .collect();

        let center: Option<Vec<CellPath>> = Some(cell_path);

        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                true,
                &center,
                false,
                false,
                &Config::default()
            ),
            one("
            | command | input |  output  |
            |:-------:| ----- |:--------:|
            |   ls    | .     | file.txt |
            |  echo   | 'hi'  |    hi    |
            |   cp    | a.txt |  b.txt   |
            ")
        );
    }

    #[test]
    fn test_center_non_existing_column() {
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "name" => Value::test_string("Alice"),
                "age" => Value::test_string("30"),
            }),
            Value::test_record(record! {
                "name" => Value::test_string("Bob"),
                "age" => Value::test_string("5"),
            }),
            Value::test_record(record! {
                "name" => Value::test_string("Charlie"),
                "age" => Value::test_string("20"),
            }),
        ]);

        let center_columns = Value::test_list(vec![Value::test_cell_path(CellPath {
            members: vec![PathMember::test_string("none", false, Casing::Sensitive)],
        })]);

        let cell_path: Vec<CellPath> = center_columns
            .into_list()
            .unwrap()
            .into_iter()
            .map(|v| v.into_cell_path().unwrap())
            .collect();

        let center: Option<Vec<CellPath>> = Some(cell_path);

        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                true,
                &center,
                false,
                false,
                &Config::default()
            ),
            one("
            | name    | age |
            | ------- | --- |
            | Alice   | 30  |
            | Bob     | 5   |
            | Charlie | 20  |
            ")
        );
    }

    #[test]
    fn test_center_complex_cell_path() {
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "k" => Value::test_string("version"),
                "v" => Value::test_string("0.104.1"),
            }),
            Value::test_record(record! {
                "k" => Value::test_string("build_time"),
                "v" => Value::test_string("2025-05-28 11:00:45 +01:00"),
            }),
        ]);

        let center_columns = Value::test_list(vec![Value::test_cell_path(CellPath {
            members: vec![
                PathMember::test_int(1, false),
                PathMember::test_string("v", false, Casing::Sensitive),
            ],
        })]);

        let cell_path: Vec<CellPath> = center_columns
            .into_list()
            .unwrap()
            .into_iter()
            .map(|v| v.into_cell_path().unwrap())
            .collect();

        let center: Option<Vec<CellPath>> = Some(cell_path);

        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                true,
                &center,
                false,
                false,
                &Config::default()
            ),
            one("
            | k          |             v              |
            | ---------- |:--------------------------:|
            | version    |          0.104.1           |
            | build_time | 2025-05-28 11:00:45 +01:00 |
            ")
        );
    }

    #[test]
    fn test_content_type_metadata() {
        let mut engine_state = Box::new(EngineState::new());
        let state_delta = {
            // Base functions that are needed for testing
            // Try to keep this working set small to keep tests running as fast as possible
            let mut working_set = StateWorkingSet::new(&engine_state);

            working_set.add_decl(Box::new(ToMd {}));
            working_set.add_decl(Box::new(Metadata {}));
            working_set.add_decl(Box::new(Get {}));

            working_set.render()
        };
        let delta = state_delta;

        engine_state
            .merge_delta(delta)
            .expect("Error merging delta");

        let cmd = "{a: 1 b: 2} | to md  | metadata | get content_type | $in";
        let result = eval_pipeline_without_terminal_expression(
            cmd,
            std::env::temp_dir().as_ref(),
            &mut engine_state,
        );
        assert_eq!(
            Value::test_string("text/markdown"),
            result.expect("There should be a result")
        );
    }

    #[test]
    fn test_escape_md_characters() {
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "name|label" => Value::test_string("orderColumns"),
                "type*" => Value::test_string("'asc' | 'desc' | 'none'"),
            }),
            Value::test_record(record! {
                "name|label" => Value::test_string("_ref_value"),
                "type*" => Value::test_string("RefObject<SampleTableRef | null>"),
            }),
            Value::test_record(record! {
                "name|label" => Value::test_string("onChange"),
                "type*" => Value::test_string("(val: string) => void\\"),
            }),
        ]);

        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                false,
                &None,
                false,
                false,
                &Config::default()
            ),
            one(r#"
            | name\|label | type* |
            | --- | --- |
            | orderColumns | 'asc' \| 'desc' \| 'none' |
            | _ref_value | RefObject<SampleTableRef \| null> |
            | onChange | (val: string) => void\\ |
            "#)
        );

        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                false,
                &None,
                true,
                false,
                &Config::default()
            ),
            one(r#"
            | name\|label | type\* |
            | --- | --- |
            | orderColumns | 'asc' \| 'desc' \| 'none' |
            | \_ref\_value | RefObject\<SampleTableRef \| null\> |
            | onChange | \(val: string\) =\> void\\ |
            "#)
        );

        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                true,
                &None,
                false,
                false,
                &Config::default()
            ),
            one(r#"
            | name\|label  | type*                             |
            | ------------ | --------------------------------- |
            | orderColumns | 'asc' \| 'desc' \| 'none'         |
            | _ref_value   | RefObject<SampleTableRef \| null> |
            | onChange     | (val: string) => void\\           |
            "#)
        );

        assert_eq!(
            table(
                value.into_pipeline_data(),
                true,
                &None,
                true,
                false,
                &Config::default()
            ),
            one(r#"
            | name\|label  | type\*                              |
            | ------------ | ----------------------------------- |
            | orderColumns | 'asc' \| 'desc' \| 'none'           |
            | \_ref\_value | RefObject\<SampleTableRef \| null\> |
            | onChange     | \(val: string\) =\> void\\          |
            "#)
        );
    }

    #[test]
    fn test_line_breaks_in_table_cells() {
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "a" => Value::test_string("line 1\nline 2"),
                "b" => Value::test_string("crlf 1\r\ncrlf 2"),
            }),
            Value::test_record(record! {
                "a" => Value::test_string("x"),
                "b" => Value::test_string("y"),
            }),
        ]);

        assert_eq!(
            table(
                value.into_pipeline_data(),
                false,
                &None,
                false,
                false,
                &Config::default()
            ),
            one("
            | a | b |
            | --- | --- |
            | line 1<br>line 2 | crlf 1<br>crlf 2 |
            | x | y |
            ")
        );
    }

    #[test]
    fn test_line_breaks_in_non_record_rows() {
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "a" => Value::test_int(1),
            }),
            Value::test_string("x\ny|z"),
        ]);

        assert_eq!(
            table(
                value.into_pipeline_data(),
                false,
                &None,
                false,
                false,
                &Config::default()
            ),
            one("
            | a |
            | --- |
            | 1 |
            | x<br>y\\|z |
            ")
        );
    }

    #[test]
    fn test_center_columns_with_escaped_names() {
        let value = Value::test_list(vec![Value::test_record(record! {
            "a\nb" => Value::test_int(1),
            "c_d" => Value::test_int(2),
            "e/f" => Value::test_int(3),
            "g" => Value::test_int(4),
        })]);

        let center: Option<Vec<CellPath>> = Some(
            ["a\nb", "c_d", "e/f"]
                .into_iter()
                .map(|name| CellPath {
                    members: vec![PathMember::test_string(name, false, Casing::Sensitive)],
                })
                .collect(),
        );

        assert_eq!(
            table(
                value.into_pipeline_data(),
                false,
                &center,
                false,
                false,
                &Config::default()
            ),
            one("
            | a<br>b | c_d | e&#x2f;f | g |
            |:---:|:---:|:---:| --- |
            | 1 | 2 | 3 | 4 |
            ")
        );

        // With --escape-md
        let value = Value::test_list(vec![Value::test_record(record! {
            "a\nb" => Value::test_int(1),
            "c_d" => Value::test_int(2),
            "g" => Value::test_int(4),
        })]);
        assert_eq!(
            table(
                value.into_pipeline_data(),
                false,
                &center,
                true,
                false,
                &Config::default()
            ),
            one("
            | a<br>b | c\\_d | g |
            |:---:|:---:| --- |
            | 1 | 2 | 4 |
            ")
        );
    }

    #[test]
    fn test_escape_html_respects_flag_for_non_record_rows() {
        for (escape_html, cell) in [(false, "<b>"), (true, "&lt;b&gt;")] {
            let value = Value::test_list(vec![
                Value::test_record(record! { "a" => Value::test_int(1) }),
                Value::test_string("<b>"),
            ]);
            let output = table(
                value.into_pipeline_data(),
                false,
                &None,
                false,
                escape_html,
                &Config::default(),
            );
            assert_eq!(output, format!("| a |\n| --- |\n| 1 |\n| {cell} |"));
        }
    }

    #[test]
    fn test_escape_html_characters() {
        let value = Value::test_list(vec![Value::test_record(record! {
            "tag" => Value::test_string("table"),
            "code" => Value::test_string(r#"<table><tr><td scope="row">Chris</td><td>HTML tables</td><td>22</td></tr><tr><td scope="row">Dennis</td><td>Web accessibility</td><td>45</td></tr></table>"#),
        })]);

        assert_eq!(
            table(
                value.clone().into_pipeline_data(),
                false,
                &None,
                false,
                true,
                &Config::default()
            ),
            one("
            | tag | code |
            | --- | --- |
            | table | &lt;table&gt;&lt;tr&gt;&lt;td scope=&quot;row&quot;&gt;Chris&lt;&#x2f;td&gt;&lt;td&gt;HTML tables&lt;&#x2f;td&gt;&lt;td&gt;22&lt;&#x2f;td&gt;&lt;&#x2f;tr&gt;&lt;tr&gt;&lt;td scope=&quot;row&quot;&gt;Dennis&lt;&#x2f;td&gt;&lt;td&gt;Web accessibility&lt;&#x2f;td&gt;&lt;td&gt;45&lt;&#x2f;td&gt;&lt;&#x2f;tr&gt;&lt;&#x2f;table&gt; |
            ")
        );

        assert_eq!(
            table(
                value.into_pipeline_data(),
                true,
                &None,
                false,
                true,
                &Config::default()
            ),
            one("
            | tag   | code                                                                                                                                                                                                                                                                                                                                    |
            | ----- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
            | table | &lt;table&gt;&lt;tr&gt;&lt;td scope=&quot;row&quot;&gt;Chris&lt;&#x2f;td&gt;&lt;td&gt;HTML tables&lt;&#x2f;td&gt;&lt;td&gt;22&lt;&#x2f;td&gt;&lt;&#x2f;tr&gt;&lt;tr&gt;&lt;td scope=&quot;row&quot;&gt;Dennis&lt;&#x2f;td&gt;&lt;td&gt;Web accessibility&lt;&#x2f;td&gt;&lt;td&gt;45&lt;&#x2f;td&gt;&lt;&#x2f;tr&gt;&lt;&#x2f;table&gt; |
            ")
        );
    }

    #[test]
    fn test_list_ordered() {
        let value = Value::test_list(vec![
            Value::test_string("one"),
            Value::test_string("two"),
            Value::test_string("three"),
        ]);

        let result = to_md(
            value.into_pipeline_data(),
            ToMdOptions {
                pretty: false,
                per_element: false,
                center: None,
                escape_md: false,
                escape_html: false,
                list_style: ListStyle::Ordered,
            },
            &Config::default(),
            Span::test_data(),
        )
        .unwrap()
        .into_value(Span::test_data())
        .unwrap()
        .into_string()
        .unwrap();

        assert_eq!(result, "1. one\n2. two\n3. three");
    }

    #[test]
    fn test_list_unordered() {
        let value = Value::test_list(vec![
            Value::test_string("apple"),
            Value::test_string("banana"),
            Value::test_string("cherry"),
        ]);

        let result = to_md(
            value.into_pipeline_data(),
            ToMdOptions {
                pretty: false,
                per_element: false,
                center: None,
                escape_md: false,
                escape_html: false,
                list_style: ListStyle::Unordered,
            },
            &Config::default(),
            Span::test_data(),
        )
        .unwrap()
        .into_value(Span::test_data())
        .unwrap()
        .into_string()
        .unwrap();

        assert_eq!(result, "* apple\n* banana\n* cherry");
    }

    #[test]
    fn test_list_with_escape_md() {
        let value = Value::test_list(vec![
            Value::test_string("*bold*"),
            Value::test_string("[link]"),
        ]);

        let result = to_md(
            value.into_pipeline_data(),
            ToMdOptions {
                pretty: false,
                per_element: false,
                center: None,
                escape_md: true,
                escape_html: false,
                list_style: ListStyle::Unordered,
            },
            &Config::default(),
            Span::test_data(),
        )
        .unwrap()
        .into_value(Span::test_data())
        .unwrap()
        .into_string()
        .unwrap();

        assert_eq!(result, "* \\*bold\\*\n* \\[link\\]");
    }

    #[test]
    fn test_list_none() {
        let value = Value::test_list(vec![
            Value::test_string("one"),
            Value::test_string("two"),
            Value::test_string("three"),
        ]);

        let result = to_md(
            value.into_pipeline_data(),
            ToMdOptions {
                pretty: false,
                per_element: false,
                center: None,
                escape_md: false,
                escape_html: false,
                list_style: ListStyle::None,
            },
            &Config::default(),
            Span::test_data(),
        )
        .unwrap()
        .into_value(Span::test_data())
        .unwrap()
        .into_string()
        .unwrap();

        assert_eq!(result, "one\ntwo\nthree");
    }

    #[test]
    fn test_empty_list() {
        let value = Value::test_list(vec![]);

        let result = to_md(
            value.into_pipeline_data(),
            ToMdOptions {
                pretty: false,
                per_element: false,
                center: None,
                escape_md: false,
                escape_html: false,
                list_style: ListStyle::Unordered,
            },
            &Config::default(),
            Span::test_data(),
        )
        .unwrap()
        .into_value(Span::test_data())
        .unwrap()
        .into_string()
        .unwrap();

        assert_eq!(result, "");
    }

    #[test]
    fn test_mixed_input_ordered() {
        // Test that list numbering is continuous even with h1/tables mixed in
        let value = Value::test_list(vec![
            Value::test_record(record! {
                "h1" => Value::test_string("Title"),
            }),
            Value::test_string("first"),
            Value::test_string("second"),
        ]);

        let result = to_md(
            value.into_pipeline_data(),
            ToMdOptions {
                pretty: false,
                per_element: true,
                center: None,
                escape_md: false,
                escape_html: false,
                list_style: ListStyle::Ordered,
            },
            &Config::default(),
            Span::test_data(),
        )
        .unwrap()
        .into_value(Span::test_data())
        .unwrap()
        .into_string()
        .unwrap();

        // h1 should not affect numbering; items should be 1. and 2.
        assert_eq!(result, "# Title\n1. first\n2. second");
    }
}
