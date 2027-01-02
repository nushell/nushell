use crate::{Query, web_tables::WebTable};
use nu_plugin::{EngineInterface, EvaluatedCall, SimplePluginCommand};
use nu_protocol::{
    Category, Example, LabeledError, Record, Signature, Span, Spanned, SyntaxShape, Value,
    test_record,
};
use scraper::{ElementRef, Html, Selector as ScraperSelector, node::Node};

pub struct QueryWeb;

impl SimplePluginCommand for QueryWeb {
    type Plugin = Query;

    fn name(&self) -> &str {
        "query web"
    }

    fn description(&self) -> &str {
        "execute selector query on html/web"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .named("query", SyntaxShape::String, "Selector query.", Some('q'))
            .switch("as-html", "Return the query output as html.", Some('m'))
            .switch(
                "as-record",
                "Return each element as a record with its tag, attributes and content.",
                Some('r'),
            )
            .named(
                "attribute",
                SyntaxShape::Any,
                "Downselect based on the given attribute.",
                Some('a'),
            )
            // TODO: use detailed shape when https://github.com/nushell/nushell/issues/13253 is resolved
            // .named(
            //     "attribute",
            //     SyntaxShape::OneOf(vec![
            //         SyntaxShape::List(Box::new(SyntaxShape::String)),
            //         SyntaxShape::String,
            //     ]),
            //     "downselect based on the given attribute",
            //     Some('a'),
            // )
            .named(
                "as-table",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "Find table based on column header list.",
                Some('t'),
            )
            .switch(
                "inspect",
                "Run in inspect mode to provide more information for determining column headers.",
                Some('i'),
            )
            .switch(
                "document",
                "Parse the input as a full HTML document instead of a fragment",
                Some('d'),
            )
            .category(Category::Network)
    }

    fn extra_description(&self) -> &str {
        "With `--as-record`, elements have the same form as in the output of `from xml`: an element is
`{tag: <name>, attributes: {<name>: <value> ...}, content: [<elements and text>]}` and a text is
`{tag: null, attributes: null, content: <text>}`. Comments are left out, and so is whitespace with a
line break between two tags, except in preformatted text such as `<pre>`."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        web_examples()
    }

    fn run(
        &self,
        _plugin: &Query,
        _engine: &EngineInterface,
        call: &EvaluatedCall,
        input: &Value,
    ) -> Result<Value, LabeledError> {
        parse_selector_params(call, input)
    }
}

pub fn web_examples() -> Vec<Example<'static>> {
    vec![
        Example {
            example: "http get https://phoronix.com | query web --query 'header' | flatten",
            description: "Retrieve all `<header>` elements from phoronix.com website",
            result: None,
        },
        Example {
            example: "http get https://en.wikipedia.org/wiki/List_of_terminal_emulators | query web --as-table ['Name', 'Type', 'Connectivity', 'User Interface', 'Operating System']",
            description: "Retrieve a html table from Wikipedia and parse it into a nushell table using table headers as guides",
            result: None,
        },
        Example {
            example: "http get https://www.nushell.sh | query web --query 'h2, h2 + p' | each {str join} | chunks 2 | each {rotate --ccw tagline description} | flatten",
            description: "Pass multiple css selectors to extract several elements within single query, group the query results together and rotate them to create a table",
            result: None,
        },
        Example {
            example: "http get http://example.com | query web --document --query body",
            description: "Parse the response as a full document so that the `<body>` element is preserved",
            result: None,
        },
        Example {
            example: "'<p>Hi <b id=x>you</b><br></p>' | query web --query p --as-record",
            description: "Turn elements and everything in them into records",
            result: Some(Value::test_list(vec![test_record! {
                "tag" => Value::test_string("p"),
                "attributes" => Value::test_record(Record::new()),
                "content" => Value::test_list(vec![
                    test_record! {
                        "tag" => Value::test_nothing(),
                        "attributes" => Value::test_nothing(),
                        "content" => Value::test_string("Hi "),
                    },
                    test_record! {
                        "tag" => Value::test_string("b"),
                        "attributes" => test_record! { "id" => Value::test_string("x") },
                        "content" => Value::test_list(vec![test_record! {
                            "tag" => Value::test_nothing(),
                            "attributes" => Value::test_nothing(),
                            "content" => Value::test_string("you"),
                        }]),
                    },
                    test_record! {
                        "tag" => Value::test_string("br"),
                        "attributes" => Value::test_record(Record::new()),
                        "content" => Value::test_list(vec![]),
                    },
                ]),
            }])),
        },
        Example {
            example: "http get https://example.org | query web --query a --attribute href",
            description: "Retrieve a specific html attribute instead of the default text",
            result: None,
        },
        Example {
            example: r#"http get https://www.rust-lang.org | query web --query 'meta[property^="og:"]' --attribute [ property content ]"#,
            description: r#"Retrieve the OpenGraph properties (`<meta property="og:...">`) from a web page"#,
            result: None,
        },
    ]
}

pub struct Selector {
    pub query: Spanned<String>,
    pub as_html: bool,
    pub as_record: bool,
    pub attribute: Value,
    pub as_table: Value,
    pub inspect: Spanned<bool>,
    pub document: bool,
}

pub fn parse_selector_params(call: &EvaluatedCall, input: &Value) -> Result<Value, LabeledError> {
    let head = call.head;
    let query: Option<Spanned<String>> = call.get_flag("query")?;
    let as_html = call.has_flag("as-html")?;
    let as_record = call.has_flag("as-record")?;
    let attribute = call
        .get_flag("attribute")?
        .unwrap_or_else(|| Value::nothing(head));
    let as_table: Value = call
        .get_flag("as-table")?
        .unwrap_or_else(|| Value::nothing(head));

    if as_record
        && let Some(other) = [
            ("as-html", as_html),
            ("attribute", !attribute.is_nothing()),
            ("as-table", !as_table.is_nothing()),
        ]
        .into_iter()
        .find_map(|(flag, set)| set.then_some(flag))
    {
        return Err(LabeledError::new("Incompatible flags")
            .with_label(format!("can't be used with `--{other}`"), call.head)
            .with_help("`--as-record` returns whole elements"));
    }

    let inspect = call.has_flag("inspect")?;
    let inspect_span = call.get_flag_span("inspect").unwrap_or(call.head);
    let document = call.has_flag("document")?;

    let selector = Selector {
        query: query.unwrap_or(Spanned {
            span: call.head,
            item: "".to_owned(),
        }),
        as_html,
        as_record,
        attribute,
        as_table,
        inspect: Spanned {
            item: inspect,
            span: inspect_span,
        },
        document,
    };

    let span = input.span();
    match input {
        Value::String { val, .. } => begin_selector_query(val.to_string(), selector, span),
        _ => Err(LabeledError::new("Requires text input")
            .with_label("expected text from pipeline", span)),
    }
}

fn begin_selector_query(
    input_html: String,
    selector: Selector,
    span: Span,
) -> Result<Value, LabeledError> {
    if let Value::List { .. } = selector.as_table {
        retrieve_tables(
            input_html.as_str(),
            &selector.as_table,
            selector.inspect.item,
            span,
        )
    } else if selector.as_record {
        execute_selector_query_as_records(
            input_html.as_str(),
            selector.query,
            selector.inspect,
            selector.document,
            span,
        )
    } else if selector.attribute.is_empty() {
        execute_selector_query(
            input_html.as_str(),
            selector.query,
            selector.as_html,
            selector.inspect,
            selector.document,
            span,
        )
    } else if let Value::List { .. } = selector.attribute {
        execute_selector_query_with_attributes(
            input_html.as_str(),
            selector.query,
            &selector.attribute,
            selector.inspect,
            selector.document,
            span,
        )
    } else {
        execute_selector_query_with_attribute(
            input_html.as_str(),
            selector.query,
            selector.attribute.as_str().unwrap_or(""),
            selector.inspect,
            selector.document,
            span,
        )
    }
}

pub fn retrieve_tables(
    input_string: &str,
    columns: &Value,
    inspect_mode: bool,
    span: Span,
) -> Result<Value, LabeledError> {
    let html = input_string;
    let mut cols: Vec<String> = Vec::new();
    if let Value::List { vals, .. } = &columns {
        for x in vals {
            if let Value::String { val, .. } = x {
                cols.push(val.to_string())
            }
        }
    }

    if inspect_mode {
        eprintln!("Passed in Column Headers = {:?}\n", cols);
        eprintln!("First 2048 HTML chars = {}\n", first_chars(html, 2048));
    }

    let tables = match WebTable::find_by_headers(html, &cols, inspect_mode) {
        Some(t) => {
            if inspect_mode {
                eprintln!("Table Found = {:#?}", t);
            }
            t
        }
        None => vec![WebTable::empty()],
    };

    if tables.len() == 1 {
        return Ok(retrieve_table(
            tables.into_iter().next().ok_or_else(|| {
                LabeledError::new("Cannot retrieve table")
                    .with_label("Error retrieving table.", span)
                    .with_help("No table found.")
            })?,
            columns,
            span,
        ));
    }

    let vals = tables
        .into_iter()
        .map(move |table| retrieve_table(table, columns, span))
        .collect();

    Ok(Value::list(vals, span))
}

fn retrieve_table(mut table: WebTable, columns: &Value, span: Span) -> Value {
    let mut cols: Vec<String> = Vec::new();
    if let Value::List { vals, .. } = &columns {
        for x in vals {
            // TODO Find a way to get the Config object here
            if let Value::String { val, .. } = x {
                cols.push(val.to_string())
            }
        }
    }

    if cols.is_empty() && !table.headers().is_empty() {
        for col in table.headers().keys() {
            cols.push(col.to_string());
        }
    }

    // We provided columns but the table has no headers, so we'll just make a single column table
    if !cols.is_empty() && table.headers().is_empty() {
        let mut record = Record::new();
        for col in &cols {
            record.push(
                col.clone(),
                Value::string("error: no data found (column name may be incorrect)", span),
            );
        }
        return Value::record(record, span);
    }

    let mut table_out = Vec::new();
    // sometimes there are tables where the first column is the headers, kind of like
    // a table has ben rotated ccw 90 degrees, in these cases all columns will be missing
    // we keep track of this with this variable so we can deal with it later
    let mut at_least_one_row_filled = false;
    // if columns are still empty, the table has no headers, so generate
    // `columnN` names and emit one record per row
    if cols.is_empty() {
        at_least_one_row_filled = true;
        for row in table.iter().filter(|item| !item.is_empty()) {
            let mut record = Record::new();
            for (counter, cell) in row.iter().enumerate() {
                record.push(format!("column{counter}"), Value::string(cell, span));
            }
            table_out.push(Value::record(record, span))
        }
    } else {
        for row in &table {
            let record = cols
                .iter()
                .map(|col| {
                    let val = row
                        .get(col)
                        .unwrap_or(&format!("Missing column: '{}'", col))
                        .to_string();

                    if !at_least_one_row_filled && val != format!("Missing column: '{}'", col) {
                        at_least_one_row_filled = true;
                    }
                    (col.clone(), Value::string(val, span))
                })
                .collect();
            table_out.push(Value::record(record, span))
        }
    }
    if !at_least_one_row_filled && !table.has_column_headers() {
        let joined_rows = vec![table.data.iter().map(|row| row.join(", ")).collect()];
        // A single row with one cell joins back into itself.
        if joined_rows != table.data {
            table.data = joined_rows;
            return retrieve_table(table, columns, span);
        }
    }
    // table_out

    Value::list(table_out, span)
}

fn execute_selector_query_with_attribute(
    input_string: &str,
    query_string: Spanned<String>,
    attribute: &str,
    inspect: Spanned<bool>,
    document: bool,
    span: Span,
) -> Result<Value, LabeledError> {
    let doc = parse_html(input_string, document);

    let vals: Vec<Value> = doc
        .select(&fallible_css(query_string, inspect)?)
        .map(|selection| {
            Value::string(
                selection.value().attr(attribute).unwrap_or("").to_string(),
                span,
            )
        })
        .collect();
    Ok(Value::list(vals, span))
}

fn execute_selector_query_with_attributes(
    input_string: &str,
    query_string: Spanned<String>,
    attributes: &Value,
    inspect: Spanned<bool>,
    document: bool,
    span: Span,
) -> Result<Value, LabeledError> {
    let doc = parse_html(input_string, document);

    let mut attrs: Vec<String> = Vec::new();
    if let Value::List { vals, .. } = &attributes {
        for x in vals {
            if let Value::String { val, .. } = x {
                attrs.push(val.to_string())
            }
        }
    }

    let vals: Vec<Value> = doc
        .select(&fallible_css(query_string, inspect)?)
        .map(|selection| {
            let mut record = Record::new();
            for attr in &attrs {
                record.push(
                    attr.to_string(),
                    Value::string(selection.value().attr(attr).unwrap_or("").to_string(), span),
                );
            }
            Value::record(record, span)
        })
        .collect();
    Ok(Value::list(vals, span))
}

fn execute_selector_query(
    input_string: &str,
    query_string: Spanned<String>,
    as_html: bool,
    inspect: Spanned<bool>,
    document: bool,
    span: Span,
) -> Result<Value, LabeledError> {
    let doc = parse_html(input_string, document);

    let vals: Vec<Value> = match as_html {
        true => doc
            .select(&fallible_css(query_string, inspect)?)
            .map(|selection| Value::string(selection.html(), span))
            .collect(),
        false => doc
            .select(&fallible_css(query_string, inspect)?)
            .map(|selection| {
                Value::list(
                    selection
                        .text()
                        .map(|text| Value::string(text, span))
                        .collect(),
                    span,
                )
            })
            .collect(),
    };

    Ok(Value::list(vals, span))
}

fn execute_selector_query_as_records(
    input_string: &str,
    query_string: Spanned<String>,
    inspect: Spanned<bool>,
    document: bool,
    span: Span,
) -> Result<Value, LabeledError> {
    let doc = parse_html(input_string, document);

    let vals = doc
        .select(&fallible_css(query_string, inspect)?)
        .map(|element| element_to_record(element, 0, span))
        .collect::<Result<_, _>>()?;
    Ok(Value::list(vals, span))
}

/// How deep elements may be nested. Sending deeper records to nushell can overflow the stack.
const MAX_DEPTH: usize = 100;

/// Builds the record of an element, in the form that `from xml` uses.
fn element_to_record(element: ElementRef, depth: usize, span: Span) -> Result<Value, LabeledError> {
    if depth > MAX_DEPTH {
        return Err(LabeledError::new("Elements are nested too deeply")
            .with_label(format!("more than {MAX_DEPTH} levels"), span)
            .with_help("select elements further inside the page with `--query`"));
    }

    let node = |tag, attributes, content| {
        let mut record = Record::with_capacity(3);
        record.push("tag", tag);
        record.push("attributes", attributes);
        record.push("content", content);
        Value::record(record, span)
    };

    let mut content = vec![];
    // The contents of a `<template>` are in a fragment inside it.
    let children = element.children().flat_map(|child| {
        let fragment = child.value().is_fragment();
        let inside = fragment.then(|| child.children()).into_iter().flatten();
        (!fragment).then_some(child).into_iter().chain(inside)
    });
    for child in children {
        match child.value() {
            Node::Text(text) => {
                if !is_line_break_between_tags(text) || is_preformatted(element) {
                    content.push(node(
                        Value::nothing(span),
                        Value::nothing(span),
                        Value::string(&**text, span),
                    ));
                }
            }
            _ => {
                if let Some(child) = ElementRef::wrap(child) {
                    content.push(element_to_record(child, depth + 1, span)?);
                }
            }
        }
    }

    let attributes = element
        .value()
        .attrs
        .iter()
        .map(|(name, value)| {
            // SVG elements can have both `href` and `xlink:href`.
            let name = match &name.prefix {
                // The prefix of `xmlns` is empty.
                Some(prefix) if !prefix.is_empty() => format!("{prefix}:{}", name.local),
                _ => name.local.to_string(),
            };
            (name, Value::string(&**value, span))
        })
        .collect();
    Ok(node(
        Value::string(element.value().name(), span),
        Value::record(attributes, span),
        Value::list(content, span),
    ))
}

/// Whether `text` is only there to format the source. HTML treats just ASCII whitespace as
/// whitespace, so `&nbsp;` is content.
fn is_line_break_between_tags(text: &str) -> bool {
    text.trim_ascii().is_empty() && text.contains('\n')
}

/// Whether whitespace in `element` is shown as it is.
fn is_preformatted(element: ElementRef) -> bool {
    std::iter::once(*element)
        .chain(element.ancestors())
        .filter_map(|node| node.value().as_element())
        .any(|element| matches!(element.name(), "pre" | "textarea" | "listing"))
}

/// Parse input HTML either as a fragment or as a full document depending on
/// the `document` flag.  `scraper` drops `<html>`, `<head>` and `<body>` when
/// parsing a fragment, which is why we need the option.
fn parse_html(input: &str, document: bool) -> Html {
    if document {
        Html::parse_document(input)
    } else {
        Html::parse_fragment(input)
    }
}

fn fallible_css(
    selector: Spanned<String>,
    inspect: Spanned<bool>,
) -> Result<ScraperSelector, LabeledError> {
    if inspect.item {
        ScraperSelector::parse("html").map_err(|e| {
            LabeledError::new("CSS query parse error")
                .with_label(e.to_string(), inspect.span)
                .with_help(
                    "cannot parse query `html` as a valid CSS selector, possibly an internal error",
                )
        })
    } else {
        ScraperSelector::parse(&selector.item).map_err(|e| {
            LabeledError::new("CSS query parse error")
                .with_label(e.to_string(), selector.span)
                .with_help("cannot parse query as a valid CSS selector")
        })
    }
}

pub fn css(selector: &str, inspect: bool) -> ScraperSelector {
    if inspect {
        ScraperSelector::parse("html").expect("Error unwrapping the default scraperselector")
    } else {
        ScraperSelector::parse(selector).expect("Error unwrapping scraperselector::parse")
    }
}

/// The first `count` characters of `text`, all of it when it has fewer.
fn first_chars(text: &str, count: usize) -> &str {
    text.char_indices()
        .nth(count)
        .map_or(text, |(end, _)| &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::record;

    const SIMPLE_LIST: &str = "
         <ul>
             <li>Coffee</li>
             <li>Tea</li>
             <li>Milk</li>
         </ul>
     ";

    const NESTED_TEXT: &str = r#"<p>Hello there, <span style="color: red;">World</span></p>"#;
    const MULTIPLE_ATTRIBUTES: &str = r#"
        <a href="https://example.org" target="_blank">Example</a>
        <a href="https://example.com" target="_self">Example</a>
    "#;

    const TABLE_NO_HEADERS: &str = "
        <table>
            <tr><td>row1-a</td><td>row1-b</td></tr>
            <tr><td>row2-a</td><td>row2-b</td></tr>
        </table>
    ";

    const TABLE_NO_HEADERS_ONE_ROW: &str = "
        <table>
            <tr><td>row1-a</td><td>row1-b</td></tr>
        </table>
    ";

    const TABLE_WITH_HEADERS: &str = "
        <table>
            <tr><th>name</th><th>type</th></tr>
            <tr><td>row1-a</td><td>dir</td></tr>
            <tr><td>row2-a</td><td>file</td></tr>
        </table>
    ";

    fn null_spanned<T: ToOwned + ?Sized>(input: &T) -> Spanned<T::Owned> {
        Spanned {
            item: input.to_owned(),
            span: Span::test_data(),
        }
    }

    #[test]
    fn test_first_child_is_not_empty() {
        assert!(
            !execute_selector_query(
                SIMPLE_LIST,
                null_spanned("li:first-child"),
                false,
                null_spanned(&false),
                /* document = */ false,
                Span::test_data()
            )
            .unwrap()
            .is_empty()
        )
    }

    #[test]
    fn test_first_child() {
        let item = execute_selector_query(
            SIMPLE_LIST,
            null_spanned("li:first-child"),
            false,
            null_spanned(&false),
            /* document = */ false,
            Span::test_data(),
        )
        .unwrap();
        let config = nu_protocol::Config::default();
        let out = item.to_expanded_string("\n", &config);
        assert_eq!("[[Coffee]]".to_string(), out)
    }

    #[test]
    fn test_nested_text_nodes() {
        let item = execute_selector_query(
            NESTED_TEXT,
            null_spanned("p:first-child"),
            false,
            null_spanned(&false),
            /* document = */ false,
            Span::test_data(),
        )
        .unwrap();
        let out = item
            .into_list()
            .unwrap()
            .into_iter()
            .map(|matches| {
                matches
                    .into_list()
                    .unwrap()
                    .into_iter()
                    .map(|text_nodes| text_nodes.coerce_into_string().unwrap())
                    .collect::<Vec<String>>()
            })
            .collect::<Vec<Vec<String>>>();

        assert_eq!(
            out,
            vec![vec!["Hello there, ".to_string(), "World".to_string()]],
        );
    }

    #[test]
    fn test_body_fragment_default() {
        // under fragment parsing the <body> element is removed, so nothing
        // should be returned
        let html = "<html><head><title>x</title></head><body><p>foo</p></body></html>";
        let result = execute_selector_query(
            html,
            null_spanned("body"),
            false,
            null_spanned(&false),
            /* document = */ false,
            Span::test_data(),
        )
        .unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_body_with_document_flag() {
        let html = "<html><head><title>x</title></head><body><p>foo</p></body></html>";
        let result = execute_selector_query(
            html,
            null_spanned("body"),
            false,
            null_spanned(&false),
            /* document = */ true,
            Span::test_data(),
        )
        .unwrap();
        assert!(!result.is_empty());
        let config = nu_protocol::Config::default();
        let out = result.to_expanded_string("\n", &config);
        assert_eq!("[[foo]]".to_string(), out);
    }

    fn table_to_records(value: Value) -> Vec<Vec<(String, String)>> {
        value
            .into_list()
            .unwrap()
            .into_iter()
            .map(|row| {
                row.into_record()
                    .unwrap()
                    .into_iter()
                    .map(|(col, cell)| (col, cell.coerce_into_string().unwrap()))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn test_table_without_headers_multiple_rows() {
        let item = retrieve_tables(
            TABLE_NO_HEADERS,
            &Value::list(Vec::new(), Span::test_data()),
            false,
            Span::test_data(),
        )
        .unwrap();

        assert_eq!(
            table_to_records(item),
            vec![
                vec![
                    ("column0".to_string(), "row1-a".to_string()),
                    ("column1".to_string(), "row1-b".to_string())
                ],
                vec![
                    ("column0".to_string(), "row2-a".to_string()),
                    ("column1".to_string(), "row2-b".to_string())
                ]
            ]
        )
    }

    #[test]
    fn test_table_without_headers_one_row() {
        let item = retrieve_tables(
            TABLE_NO_HEADERS_ONE_ROW,
            &Value::list(Vec::new(), Span::test_data()),
            false,
            Span::test_data(),
        )
        .unwrap();

        assert_eq!(
            table_to_records(item),
            vec![vec![
                ("column0".to_string(), "row1-a".to_string()),
                ("column1".to_string(), "row1-b".to_string())
            ]]
        )
    }

    #[test]
    fn test_table_with_headers() {
        let item = retrieve_tables(
            TABLE_WITH_HEADERS,
            &Value::list(Vec::new(), Span::test_data()),
            false,
            Span::test_data(),
        )
        .unwrap();

        // header names are collected from a HashMap, so column order is not
        // guaranteed; sort each record's fields before comparing
        let mut out = table_to_records(item);
        for row in out.iter_mut() {
            row.sort();
        }

        assert_eq!(
            out,
            vec![
                vec![
                    ("name".to_string(), "row1-a".to_string()),
                    ("type".to_string(), "dir".to_string())
                ],
                vec![
                    ("name".to_string(), "row2-a".to_string()),
                    ("type".to_string(), "file".to_string())
                ]
            ]
        )
    }

    #[test]
    fn test_nested_table_does_not_add_rows_or_cells_to_outer_table() {
        let html = "
            <table>
                <thead><tr><th>A</th><th>B</th><th>C</th></tr></thead>
                <tbody>
                    <tr>
                        <td>1</td>
                        <td><table>
                            <tr><td>Picture</td><td>Name</td></tr>
                            <tr><td>Score</td></tr>
                        </table></td>
                        <td>3</td>
                    </tr>
                </tbody>
                <tfoot><tr><td>4</td><td>5</td><td>6</td></tr></tfoot>
            </table>
        ";
        let span = Span::test_data();
        let columns = Value::list(
            ["A", "B", "C"]
                .into_iter()
                .map(|name| Value::string(name, span))
                .collect(),
            span,
        );

        let result = retrieve_tables(html, &columns, false, span).unwrap();

        let nested_text = "\n                            PictureName\n                            Score\n                        ";
        assert_eq!(
            table_to_records(result),
            [
                [("A", "1"), ("B", nested_text), ("C", "3")],
                [("A", "4"), ("B", "5"), ("C", "6")],
            ]
            .map(|row| row.map(|(col, val)| (col.to_owned(), val.to_owned())))
        );
    }

    #[test]
    fn test_table_with_cell_spans() {
        let html = r#"
            <table>
                <tr><th>A</th><th>B</th><th>C</th><th>D</th></tr>
                <tr><td>1</td><td colspan="2" rowspan="2">2</td><td>3</td></tr>
                <tr><td>4</td><td>5</td></tr>
            </table>
        "#;
        let span = Span::test_data();
        let columns = Value::list(
            ["A", "B", "C", "D"]
                .into_iter()
                .map(|name| Value::string(name, span))
                .collect(),
            span,
        );

        let result = retrieve_tables(html, &columns, false, span).unwrap();
        assert_eq!(
            table_to_records(result),
            [
                [("A", "1"), ("B", "2"), ("C", ""), ("D", "3")],
                [("A", "4"), ("B", ""), ("C", ""), ("D", "5")],
            ]
            .map(|row| row.map(|(col, val)| (col.to_owned(), val.to_owned())))
        );
    }

    #[test]
    fn test_table_with_header_colspan_and_row_groups() {
        let html = r#"
            <table>
                <thead>
                    <tr><th rowspan="2">A</th><th colspan="2">B</th><th rowspan="2">C</th></tr>
                    <tr><th>Left</th><th>Right</th></tr>
                </thead>
                <tbody>
                    <tr><td>1</td><th>2</th><td>x</td><td rowspan="0">3</td></tr>
                    <tr><th scope="row">4</th></tr>
                </tbody>
                <tbody><tr><td>5</td><td>6</td><td>7</td><td>8</td></tr></tbody>
            </table>
        "#;
        let span = Span::test_data();
        let columns = Value::list(
            ["A", "B", "C"]
                .into_iter()
                .map(|name| Value::string(name, span))
                .collect(),
            span,
        );

        let result = retrieve_tables(html, &columns, false, span).unwrap();
        assert_eq!(
            table_to_records(result),
            [
                [("A", "1"), ("B", "2"), ("C", "3")],
                [("A", "4"), ("B", "Missing column: 'B'"), ("C", "")],
                [("A", "5"), ("B", "6"), ("C", "8")],
            ]
            .map(|row| row.map(|(col, val)| (col.to_owned(), val.to_owned())))
        );
    }

    #[test]
    fn test_missing_column_after_nested_table_in_colspan_cell() {
        let html = r#"
            <table>
                <tr><th>A</th><th>B</th><th>C</th></tr>
                <tr><td colspan="2"><table><tr><td>1</td><td>2</td></tr></table></td></tr>
            </table>
        "#;
        let span = Span::test_data();
        let columns = Value::list(vec![Value::string("C", span)], span);

        let result = retrieve_tables(html, &columns, false, span).unwrap();

        assert_eq!(
            table_to_records(result),
            vec![vec![("C".to_owned(), "Missing column: 'C'".to_owned())]]
        );
    }

    #[test]
    fn test_nested_table_matches_its_own_headers() {
        let html = "
            <table><tr><td>
                <table>
                    <tr><th>Item</th></tr>
                    <tr><td>Inner text</td></tr>
                </table>
            </td></tr></table>
        ";
        let span = Span::test_data();
        let columns = Value::list(vec![Value::string("Item", span)], span);

        let result = retrieve_tables(html, &columns, false, span).unwrap();

        assert_eq!(
            table_to_records(result),
            vec![vec![("Item".to_owned(), "Inner text".to_owned())]]
        );
    }

    #[test]
    fn test_multiple_attributes() {
        let item = execute_selector_query_with_attributes(
            MULTIPLE_ATTRIBUTES,
            null_spanned("a"),
            &Value::list(
                vec![
                    Value::string("href".to_string(), Span::test_data()),
                    Value::string("target".to_string(), Span::test_data()),
                ],
                Span::test_data(),
            ),
            null_spanned(&false),
            /* document = */ false,
            Span::test_data(),
        )
        .unwrap();
        let out = item
            .into_list()
            .unwrap()
            .into_iter()
            .map(|matches| {
                matches
                    .into_record()
                    .unwrap()
                    .into_iter()
                    .map(|(key, value)| (key, value.coerce_into_string().unwrap()))
                    .collect::<Vec<(String, String)>>()
            })
            .collect::<Vec<Vec<(String, String)>>>();

        assert_eq!(
            out,
            vec![
                vec![
                    ("href".to_string(), "https://example.org".to_string()),
                    ("target".to_string(), "_blank".to_string())
                ],
                vec![
                    ("href".to_string(), "https://example.com".to_string()),
                    ("target".to_string(), "_self".to_string())
                ]
            ]
        )
    }

    #[test]
    fn inspect_shows_the_first_2048_characters() {
        let page = format!("{}é{}", "a".repeat(2046), "b".repeat(4096));
        assert_eq!(first_chars(&page, 2048), format!("{}éb", "a".repeat(2046)));
        assert_eq!(first_chars("<p>", 2048), "<p>");
    }

    fn as_records(html: &str, query: &str) -> Result<Value, LabeledError> {
        execute_selector_query_as_records(
            html,
            null_spanned(query),
            null_spanned(&false),
            /* document = */ false,
            Span::test_data(),
        )
    }

    fn element(tag: &str, attributes: Record, content: Vec<Value>) -> Value {
        test_record! {
            "tag" => Value::test_string(tag),
            "attributes" => Value::test_record(attributes),
            "content" => Value::test_list(content),
        }
    }

    fn text(text: &str) -> Value {
        test_record! {
            "tag" => Value::test_nothing(),
            "attributes" => Value::test_nothing(),
            "content" => Value::test_string(text),
        }
    }

    #[test]
    fn test_as_record() {
        // Unclosed tags, an entity, a comment and indentation, as in a bookmarks export.
        let html = r#"
            <DL>
                <DT><A HREF="https://example.org" TAGS="">One &amp; two</A>
                <!-- comment -->
                <DD>Some <b>bold</b> <i>text</i><br>
            </DL>
        "#;
        let attributes = record! {
            "href" => Value::test_string("https://example.org"),
            "tags" => Value::test_string(""),
        };
        let expected = element(
            "dl",
            Record::new(),
            vec![
                element(
                    "dt",
                    Record::new(),
                    vec![element("a", attributes, vec![text("One & two")])],
                ),
                element(
                    "dd",
                    Record::new(),
                    vec![
                        text("Some "),
                        element("b", Record::new(), vec![text("bold")]),
                        text(" "),
                        element("i", Record::new(), vec![text("text")]),
                        element("br", Record::new(), vec![]),
                    ],
                ),
            ],
        );
        assert_eq!(as_records(html, "dl"), Ok(Value::test_list(vec![expected])));
    }

    #[test]
    fn test_as_record_attributes_with_a_prefix() {
        let attributes = record! {
            "href" => Value::test_string("#a"),
            "xlink:href" => Value::test_string("#b"),
            "xmlns" => Value::test_string("http://www.w3.org/2000/svg"),
        };
        assert_eq!(
            as_records(
                r##"<svg><use href="#a" xlink:href="#b" xmlns="http://www.w3.org/2000/svg"></use></svg>"##,
                "use"
            ),
            Ok(Value::test_list(vec![element("use", attributes, vec![])]))
        );
    }

    #[test]
    fn test_as_record_keeps_preformatted_whitespace() {
        let line = |code| element("i", Record::new(), vec![text(code)]);
        assert_eq!(
            as_records("<pre><code><i>ls</i>\n<i>pwd</i></code></pre>", "code"),
            Ok(Value::test_list(vec![element(
                "code",
                Record::new(),
                vec![line("ls"), text("\n"), line("pwd")]
            )]))
        );
        assert_eq!(
            as_records("<p>&nbsp;\n</p>", "p"),
            Ok(Value::test_list(vec![element(
                "p",
                Record::new(),
                vec![text("\u{a0}\n")]
            )]))
        );
    }

    #[test]
    fn test_as_record_template() {
        assert_eq!(
            as_records("<template><p>x</p></template>", "template"),
            Ok(Value::test_list(vec![element(
                "template",
                Record::new(),
                vec![element("p", Record::new(), vec![text("x")])]
            )]))
        );
    }

    #[test]
    fn test_as_record_without_match() {
        assert_eq!(as_records("<p>x</p>", "b"), Ok(Value::test_list(vec![])));
    }

    #[test]
    fn test_as_record_nested_too_deeply() {
        let nested = |levels| format!("<p></p><section>{}", "<div>".repeat(levels));
        assert!(as_records(&nested(MAX_DEPTH), "section").is_ok());
        let err = as_records(&nested(MAX_DEPTH + 1), "section").unwrap_err();
        assert_eq!(err.msg, "Elements are nested too deeply");
    }

    #[test]
    fn test_as_record_example() {
        let example = web_examples()
            .into_iter()
            .find(|example| example.example.contains("--as-record"))
            .unwrap();
        let html = example.example.split('\'').nth(1).unwrap();
        assert_eq!(as_records(html, "p").ok(), example.result);
    }
}
