use crate::Query;
use nu_plugin::{EngineInterface, EvaluatedCall, SimplePluginCommand};
use nu_protocol::{
    Category, Example, LabeledError, Record, Signature, Span, Spanned, SyntaxShape, Type, Value,
    record,
};
use sxd_document::parser;
use sxd_xpath::{Context, Factory};

pub struct QueryXml;

impl SimplePluginCommand for QueryXml {
    type Plugin = Query;

    fn name(&self) -> &str {
        "query xml"
    }

    fn description(&self) -> &str {
        "Execute XPath 1.0 query on XML input"
    }

    fn extra_description(&self) -> &str {
        "Scalar results (Number, String, Boolean) are returned as nu scalars.
Output of the nodeset results depends on the flags used:
    - No flags: returns a table with `string_value` column.
    - You have to specify `--output-string-value` to include `string_value` in the output when using any other `--output-*` flags.
    - `--output-type` includes `type` column with node type.
    - `--output-names` includes `local_name`, `prefixed_name`, and `namespace` columns.
        "
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .required("query", SyntaxShape::Any, "XPath query or record of named XPath queries.")
            .named(
                "namespaces",
                SyntaxShape::record(),
                "Map of prefixes to namespace URIs.",
                Some('n'),
            )
            .switch(
                "output-string-value",
                "Include `string_value` in the nodeset output. Enabled by default when no other output flags are used.",
                None,
            )
            .switch(
                "output-type",
                "Include `type` in the nodeset output. Off by default.",
                None,
            )
            .switch(
                "output-names",
                "Include `local_name`, `prefixed_name`, and `namespace` in the nodeset output. Off by default.",
                None,
            )
            .input_output_types(vec![
                (Type::String, Type::Any),
            ])
            .category(Category::Filters)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            // full output
            Example {
                description: "Query namespaces on the root element of an SVG file",
                example: r#"http get --raw https://www.w3.org/TR/SVG/images/conform/smiley.svg
    | query xml '/svg:svg/namespace::*' --output-string-value --output-names --output-type --namespaces {svg: "http://www.w3.org/2000/svg"}"#,
                result: None,
            },
            // scalar output
            Example {
                description: "Query the language of Nushell blog (`xml:` prefix is always available)",
                example: "http get --raw https://www.nushell.sh/atom.xml
    | query xml 'string(/*/@xml:lang)'",
                result: None,
            },
            // query attributes
            Example {
                description: "Query all XLink targets in SVG document",
                example: r#"http get --raw https://www.w3.org/TR/SVG/images/conform/smiley.svg
    | query xml '//*/@xlink:href' --namespaces {xlink: "http://www.w3.org/1999/xlink"}"#,
                result: None,
            },
            // default output
            Example {
                description: "Get recent Nushell news",
                example: r#"http get --raw https://www.nushell.sh/atom.xml
    | query xml '//atom:entry/atom:title|//atom:entry/atom:link/@href' --namespaces {atom: "http://www.w3.org/2005/Atom"}
    | window 2 --stride 2
    | each { {title: $in.0.string_value, link: $in.1.string_value} }"#,
                result: None,
            },
        ]
    }

    fn run(
        &self,
        _plugin: &Query,
        _engine: &EngineInterface,
        call: &EvaluatedCall,
        input: &Value,
    ) -> Result<Value, LabeledError> {
        let query: Option<Spanned<Value>> = call.opt(0)?;
        let namespaces: Option<Record> = call.get_flag::<Record>("namespaces")?;

        match query {
            Some(Spanned {
                item: Value::String { .. },
                ..
            }) => execute_xpath_query(call, input, query, namespaces),
            Some(Spanned {
                item: Value::Record { val, .. },
                ..
            }) => {
                validate_xpath_queries(&val)?;
                execute_multiple_xpath_queries(call, input, &val, namespaces)
            }
            Some(Spanned { item, span }) => Err(LabeledError::new("problem with input data")
                .with_label(
                    format!("expected a string or record, found {}", item.get_type()),
                    span,
                )),
            None => execute_xpath_query(call, input, query, namespaces),
        }
    }
}

pub fn execute_xpath_query(
    call: &EvaluatedCall,
    input: &Value,
    query: Option<Spanned<Value>>,
    namespaces: Option<Record>,
) -> Result<Value, LabeledError> {
    let (query_string, span) = match &query {
        Some(Spanned {
            item: Value::String { val, .. },
            span,
        }) => (val.as_str(), *span),
        Some(Spanned { item, span }) => {
            return Err(LabeledError::new("problem with input data").with_label(
                format!("expected a string, found {}", item.get_type()),
                *span,
            ));
        }
        None => {
            return Err(
                LabeledError::new("problem with input data").with_label("query missing", call.head)
            );
        }
    };

    let node_output_options = NodeOutputOptions::from_call(call);

    let xpath = build_xpath(query_string, span)?;
    let (package, context) = prepare_xml_context(call, input, namespaces)?;
    let document = package.as_document();

    match xpath.evaluate(&context, document.root()) {
        Ok(result) => Ok(convert_xpath_result(result, &node_output_options, call)),
        Err(err) => Err(LabeledError::new("xpath query error").with_label(err.to_string(), span)),
    }
}

fn convert_xpath_result(
    result: sxd_xpath::Value<'_>,
    node_output_options: &NodeOutputOptions,
    call: &EvaluatedCall,
) -> Value {
    match result {
        sxd_xpath::Value::Boolean(b) => Value::bool(b, call.head),
        sxd_xpath::Value::Number(n) => Value::float(n, call.head),
        sxd_xpath::Value::String(s) => Value::string(s, call.head),
        sxd_xpath::Value::Nodeset(ns) => {
            let records: Vec<Value> = ns
                .document_order()
                .into_iter()
                .map(|n| node_to_record(n, node_output_options, call.head))
                .collect();

            Value::list(records, call.head)
        }
    }
}

fn execute_multiple_xpath_queries(
    call: &EvaluatedCall,
    input: &Value,
    queries: &Record,
    namespaces: Option<Record>,
) -> Result<Value, LabeledError> {
    if queries.is_empty() {
        return Ok(Value::record(Record::new(), call.head));
    }

    let node_output_options = NodeOutputOptions::from_call(call);
    let (package, context) = prepare_xml_context(call, input, namespaces)?;
    let document = package.as_document();

    let mut results = Record::new();

    for (name, query) in queries.iter() {
        let Value::String {
            val: query_string, ..
        } = query
        else {
            unreachable!("query types are validated before execution");
        };

        let xpath = build_xpath(query_string, query.span())?;

        let result = xpath.evaluate(&context, document.root()).map_err(|err| {
            LabeledError::new("xpath query error").with_label(err.to_string(), call.head)
        })?;

        results.insert(
            name.clone(),
            convert_xpath_result(result, &node_output_options, call),
        );
    }

    Ok(Value::record(results, call.head))
}

fn validate_xpath_queries(queries: &Record) -> Result<(), LabeledError> {
    for (name, query) in queries.iter() {
        match query {
            Value::String { .. } => {}
            _ => {
                return Err(LabeledError::new("problem with input data").with_label(
                    format!(
                        "expected a string for query '{}', found {}",
                        name,
                        query.get_type()
                    ),
                    query.span(),
                ));
            }
        }
    }

    Ok(())
}

fn prepare_xml_context(
    call: &EvaluatedCall,
    input: &Value,
    namespaces: Option<Record>,
) -> Result<(sxd_document::Package, Context<'static>), LabeledError> {
    let input_string = input.coerce_str()?;
    let package = parser::parse(&input_string).map_err(|err| {
        LabeledError::new("Invalid XML document").with_label(err.to_string(), input.span())
    })?;

    let mut context = Context::new();
    let mut namespaces = namespaces.unwrap_or_default();

    if namespaces.get("xml").is_none() {
        // XML namespace is always present, so we add it explicitly.
        // It's used in attributes like `xml:lang`, `xml:base`, etc.
        namespaces.insert(
            "xml",
            Value::string("http://www.w3.org/XML/1998/namespace", call.head),
        );
    }

    // NB: `xmlns:whatever=` or `xmlns=` may look like an attribute, but XPath doesn't treat it as such.
    // Those are namespaces, and they are available through a separate axis (`namespace::`)
    // Thus we don't need to register a namespace for `xmlns` prefix.
    for (prefix, uri) in namespaces {
        context.set_namespace(prefix.as_str(), uri.into_string()?.as_str());
    }

    Ok((package, context))
}

fn node_to_record(
    n: sxd_xpath::nodeset::Node<'_>,
    options: &NodeOutputOptions,
    span: Span,
) -> Value {
    use sxd_xpath::nodeset::Node;

    let mut record = record! {};

    if options.string_value {
        record.push("string_value", Value::string(n.string_value(), span));
    }

    if options.type_ {
        record.push(
            "type",
            match n {
                Node::Element(..) => Value::string("element", span),
                Node::Attribute(..) => Value::string("attribute", span),
                Node::Text(..) => Value::string("text", span),
                Node::Comment(..) => Value::string("comment", span),
                Node::ProcessingInstruction(..) => Value::string("processing_instruction", span),
                Node::Root(..) => Value::string("root", span),
                Node::Namespace(..) => Value::string("namespace", span),
            },
        );
    }

    if options.names {
        record.push(
            "local_name",
            match n.expanded_name() {
                Some(name) => Value::string(name.local_part(), span),
                None => Value::nothing(span),
            },
        );
        record.push(
            "namespace",
            match n.expanded_name() {
                Some(name) => match name.namespace_uri() {
                    Some(uri) => Value::string(uri, span),
                    None => Value::nothing(span),
                },
                None => Value::nothing(span),
            },
        );
        record.push(
            "prefixed_name",
            match n.prefixed_name() {
                Some(name) => Value::string(name, span),
                None => Value::nothing(span),
            },
        );
    }

    Value::record(record, span)
}

fn build_xpath(xpath_str: &str, span: Span) -> Result<sxd_xpath::XPath, LabeledError> {
    let factory = Factory::new();

    match factory.build(xpath_str) {
        Ok(xpath) => xpath.ok_or_else(|| {
            LabeledError::new("invalid xpath query").with_label("the query must not be empty", span)
        }),
        Err(err) => Err(LabeledError::new("invalid xpath query").with_label(err.to_string(), span)),
    }
}

struct NodeOutputOptions {
    string_value: bool,
    type_: bool,
    names: bool,
}

impl NodeOutputOptions {
    fn from_call(call: &EvaluatedCall) -> Self {
        match (
            call.has_flag("output-string-value")
                .expect("output-string-value flag"),
            call.has_flag("output-type").expect("output-type flag"),
            call.has_flag("output-names").expect("output-names flag"),
        ) {
            // no flags - old behavior - single column
            (false, false, false) => NodeOutputOptions {
                string_value: true,
                type_: false,
                names: false,
            },
            (string_value, type_, names) => NodeOutputOptions {
                string_value,
                type_,
                names,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::execute_xpath_query as query;
    use nu_plugin::EvaluatedCall;
    use nu_protocol::{IntoSpanned, Record, Span, Spanned, Value, record};

    #[test]
    fn position_function_in_predicate() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        let text = Value::string(
            r#"<?xml version="1.0" encoding="UTF-8"?><a><b/><b/></a>"#,
            Span::test_data(),
        );

        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string("count(//a/*[position() = 2])", Span::test_data()),
            span: Span::test_data(),
        };

        let actual = query(&call, &text, Some(spanned_str), None).expect("test should not fail");

        assert_eq!(actual, Value::test_float(1.0));
    }

    #[test]
    fn functions_implicitly_coerce_argument_types() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        let text = Value::string(
            r#"<?xml version="1.0" encoding="UTF-8"?><a>true</a>"#,
            Span::test_data(),
        );

        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string("count(//*[contains(., true)])", Span::test_data()),
            span: Span::test_data(),
        };

        let actual = query(&call, &text, Some(spanned_str), None).expect("test should not fail");

        assert_eq!(actual, Value::test_float(1.0));
    }

    #[test]
    fn namespaces_are_used() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        // document uses `dp` ("document prefix") as a prefix
        let text = Value::string(
            r#"<?xml version="1.0" encoding="UTF-8"?><a xmlns:dp="http://example.com/ns"><dp:b>yay</dp:b></a>"#,
            Span::test_data(),
        );

        // but query uses `qp` ("query prefix") as a prefix
        let namespaces = record! {
            "qp" => Value::string("http://example.com/ns", Span::test_data()),
        };

        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string("//qp:b/text()", Span::test_data()),
            span: Span::test_data(),
        };

        let actual =
            query(&call, &text, Some(spanned_str), Some(namespaces)).expect("test should not fail");

        let expected = Value::list(
            vec![Value::test_record(record! {
                "string_value" => Value::string("yay", Span::test_data()),
            })],
            Span::test_data(),
        );

        // and yet it should work regardless
        assert_eq!(actual, expected);
    }

    #[test]
    fn number_returns_float() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        let text = Value::test_string(r#"<?xml version="1.0" encoding="UTF-8"?><elt/>"#);

        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string("count(/elt)", Span::test_data()),
            span: Span::test_data(),
        };

        let actual = query(&call, &text, Some(spanned_str), None).expect("test should not fail");

        assert_eq!(actual, Value::test_float(1.0));
    }

    #[test]
    fn boolean_returns_bool() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        let text = Value::test_string(r#"<?xml version="1.0" encoding="UTF-8"?><elt/>"#);

        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string("false()", Span::test_data()),
            span: Span::test_data(),
        };

        let actual = query(&call, &text, Some(spanned_str), None).expect("test should not fail");

        assert_eq!(actual, Value::test_bool(false));
    }

    #[test]
    fn string_returns_string() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        let text = Value::test_string(r#"<?xml version="1.0" encoding="UTF-8"?><elt/>"#);

        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string("local-name(/elt)", Span::test_data()),
            span: Span::test_data(),
        };

        let actual = query(&call, &text, Some(spanned_str), None).expect("test should not fail");

        assert_eq!(actual, Value::test_string("elt"));
    }

    #[test]
    fn nodeset_returns_table() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        let text = Value::test_string(r#"<?xml version="1.0" encoding="UTF-8"?><elt>hello</elt>"#);

        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string("/elt", Span::test_data()),
            span: Span::test_data(),
        };

        let actual = query(&call, &text, Some(spanned_str), None).expect("test should not fail");

        let expected = Value::list(
            vec![Value::test_record(record! {
                "string_value" => Value::string("hello", Span::test_data()),
            })],
            Span::test_data(),
        );

        assert_eq!(actual, expected);
    }

    #[test]
    fn have_to_specify_output_string_value_explicitly_with_other_output_flags() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![(
                "output-type".to_string().into_spanned(Span::test_data()),
                Some(Value::test_bool(true)),
            )],
        };

        let text = Value::test_string(r#"<?xml version="1.0" encoding="UTF-8"?><elt>hello</elt>"#);

        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string("/elt", Span::test_data()),
            span: Span::test_data(),
        };

        let actual = query(&call, &text, Some(spanned_str), None).expect("test should not fail");

        let expected = Value::test_list(vec![Value::test_record(record! {
            "type" => Value::test_string("element"),
        })]);

        assert_eq!(actual, expected);
    }

    #[test]
    fn output_string_value_adds_string_value_column() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![
                (
                    "output-string-value"
                        .to_string()
                        .into_spanned(Span::test_data()),
                    Some(Value::test_bool(true)),
                ),
                (
                    "output-type".to_string().into_spanned(Span::test_data()),
                    Some(Value::test_bool(true)),
                ),
            ],
        };

        let text = Value::test_string(r#"<?xml version="1.0" encoding="UTF-8"?><elt>hello</elt>"#);
        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string("/elt", Span::test_data()),
            span: Span::test_data(),
        };

        let actual = query(&call, &text, Some(spanned_str), None).expect("test should not fail");

        let expected = Value::test_list(vec![Value::test_record(record! {
            "string_value" => Value::test_string("hello"),
            "type" => Value::test_string("element"),
        })]);

        assert_eq!(actual, expected);
    }

    #[test]
    fn output_names_adds_names_columns() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![
                (
                    "output-names".to_string().into_spanned(Span::test_data()),
                    Some(Value::test_bool(true)),
                ),
                (
                    "output-string-value"
                        .to_string()
                        .into_spanned(Span::test_data()),
                    Some(Value::test_bool(true)),
                ),
            ],
        };

        let text = Value::test_string(
            r#"<?xml version="1.0" encoding="UTF-8"?><elt xmlns="http://www.w3.org/2000/svg">hello</elt>"#,
        );
        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string("/svg:elt", Span::test_data()),
            span: Span::test_data(),
        };

        let namespaces = record! {
            "svg" => Value::test_string("http://www.w3.org/2000/svg"),
        };

        let actual =
            query(&call, &text, Some(spanned_str), Some(namespaces)).expect("test should not fail");

        let expected = Value::test_list(vec![Value::test_record(record! {
            "string_value" => Value::test_string("hello"),
            "local_name" => Value::test_string("elt"),
            "namespace" => Value::test_string("http://www.w3.org/2000/svg"),
            "prefixed_name" => Value::test_string("elt"),
        })]);

        assert_eq!(actual, expected);
    }

    #[test]
    fn xml_namespace_is_always_present() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        let text = Value::test_string(
            r#"<?xml version="1.0" encoding="UTF-8"?><elt xml:lang="en">hello</elt>"#,
        );

        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string("string(/elt/@xml:lang)", Span::test_data()),
            span: Span::test_data(),
        };

        let actual = query(&call, &text, Some(spanned_str), None).expect("test should not fail");

        assert_eq!(actual, Value::test_string("en"));
    }

    #[test]
    fn multiple_queries_return_named_results() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        let text = Value::test_string("<root><a>one</a><a>two</a><b>three</b></root>");

        let queries = record! {
            "items" => Value::test_string("//a"),
            "count" => Value::test_string("count(//a)"),
            "exists" => Value::test_string("boolean(//b)"),
            "first" => Value::test_string("string((//a)[1])"),
        };

        let actual = super::execute_multiple_xpath_queries(&call, &text, &queries, None)
            .expect("queries should succeed");

        let expected = Value::test_record(record! {
            "items" => Value::test_list(vec![
                Value::test_record(record! {
                    "string_value" => Value::test_string("one"),
                }),
                Value::test_record(record! {
                    "string_value" => Value::test_string("two"),
                }),
            ]),
            "count" => Value::test_float(2.0),
            "exists" => Value::test_bool(true),
            "first" => Value::test_string("one"),
        });

        assert_eq!(actual, expected);
    }

    #[test]
    fn multiple_queries_use_namespaces() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        let text = Value::test_string(
            r#"<root xmlns:dp="http://example.com/ns">
            <dp:item xml:lang="en">hello</dp:item>
            <dp:item xml:lang="sv">hej</dp:item>
        </root>"#,
        );

        let namespaces = record! {
            "qp" => Value::test_string("http://example.com/ns"),
        };

        let queries = record! {
            "items" => Value::test_string("//qp:item"),
            "languages" => Value::test_string("//qp:item/@xml:lang"),
        };

        let actual =
            super::execute_multiple_xpath_queries(&call, &text, &queries, Some(namespaces))
                .expect("queries should succeed");

        let expected = Value::test_record(record! {
            "items" => Value::test_list(vec![
                Value::test_record(record! {
                    "string_value" => Value::test_string("hello"),
                }),
                Value::test_record(record! {
                    "string_value" => Value::test_string("hej"),
                }),
            ]),
            "languages" => Value::test_list(vec![
                Value::test_record(record! {
                    "string_value" => Value::test_string("en"),
                }),
                Value::test_record(record! {
                    "string_value" => Value::test_string("sv"),
                }),
            ]),
        });

        assert_eq!(actual, expected);
    }

    #[test]
    fn multiple_queries_report_invalid_xpath() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        let text = Value::test_string("<root><a>hello</a></root>");

        let queries = record! {
            "valid" => Value::test_string("//a"),
            "invalid" => Value::test_string("//*["),
        };

        let error = super::execute_multiple_xpath_queries(&call, &text, &queries, None)
            .expect_err("invalid XPath should fail");

        assert_eq!(error.labels[0].span, Span::test_data());
    }

    #[test]
    fn empty_query_record_returns_empty_record() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        // Intentionally invalid XML: no query means no parsing should happen.
        let text = Value::test_string("<root>");

        let queries = Record::new();

        let actual = super::execute_multiple_xpath_queries(&call, &text, &queries, None)
            .expect("empty query record should succeed");

        assert_eq!(actual, Value::test_record(Record::new()));
    }

    #[test]
    fn multiple_queries_reject_non_string_values() {
        let queries = record! {
            "valid" => Value::test_string("//a"),
            "invalid" => Value::test_int(42),
        };

        let error = super::validate_xpath_queries(&queries)
            .expect_err("non-string query values should be rejected");

        assert_eq!(error.labels[0].span, Span::test_data());
    }
}
