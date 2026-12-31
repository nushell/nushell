use crate::Query;
use nu_plugin::{EngineInterface, EvaluatedCall, SimplePluginCommand};
use nu_protocol::{
    Category, Example, LabeledError, Record, Signature, Span, Spanned, SyntaxShape, Type, Value,
    record,
};
use std::collections::HashMap;
use sxd_document::parser;
use sxd_xpath::{Context, Factory, nodeset::Node};

/// Paths computed for the nodes of one query. sxd nodes hash and compare by document identity,
/// which is stable while the document is alive.
#[derive(Default)]
struct NodePathCache<'a> {
    paths: HashMap<Node<'a>, String>,
}

pub struct QueryXml;

impl SimplePluginCommand for QueryXml {
    type Plugin = Query;

    fn name(&self) -> &str {
        "query xml"
    }

    fn description(&self) -> &str {
        "Execute XPath 1.0 queries on XML input"
    }

    fn extra_description(&self) -> &str {
        "The query argument accepts either one XPath expression as a string or a record of named XPath expressions. When a record is provided, the result is a record with the same keys and each value contains the corresponding XPath result.

Scalar results (Number, String, Boolean) are returned as nu scalars.
Output of the nodeset results depends on the flags used:
    - No flags: returns a table with `string_value` column.
    - You have to specify `--output-string-value` to include `string_value` in the output when using any other `--output-*` flags.
    - `--output-type` includes `type` column with node type.
    - `--output-names` includes `local_name`, `prefixed_name`, and `namespace` columns.
    - `--output-attributes` includes an `attributes` record keyed by prefixed name for elements, or null for other nodes.
    - `--output-path` includes `path` column with the node's XPath-like location in the document.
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
            .switch(
                "output-attributes",
                "Include `attributes` in the nodeset output. Off by default.",
                None,
            )
            .switch(
                "output-path",
                "Include `path` in the nodeset output. Off by default.",
                None,
            )
            .input_output_types(vec![(Type::String, Type::Any)])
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
            Example {
                description: "Get attributes alongside the text of each matching element",
                example: r#"'<root><item id="1">one</item></root>' | query xml '//item' --output-attributes --output-string-value"#,
                result: None,
            },
            // query attributes
            Example {
                description: "Query all XLink targets in SVG document",
                example: r#"http get --raw https://www.w3.org/TR/SVG/images/conform/smiley.svg
    | query xml '//*/@xlink:href' --namespaces {xlink: "http://www.w3.org/1999/xlink"}"#,
                result: None,
            },
            // paths
            Example {
                description: "Find the XML path of each matching element",
                example: r#"http get --raw https://www.nushell.sh/atom.xml
    | query xml '//atom:entry/atom:title' --output-path --namespaces {atom: "http://www.w3.org/2005/Atom"}"#,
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
            Example {
                description: "Query multiple XPath expressions and return named results",
                example: r#"open --raw library.xml 
    | query xml {
        titles: "//book/title",
        authors: "//book/author",
        book_count: "count(//book)"
    }"#,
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
            }) => execute_multiple_xpath_queries(call, input, &val, namespaces),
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

    let node_output_options = NodeOutputOptions::from_call(call)?;

    let xpath = build_xpath(query_string, span)?;
    let (package, context) = parse_xml_and_prepare_context(call, input, namespaces)?;
    let document = package.as_document();

    let result = evaluate_xpath(&xpath, &context, Node::Root(document.root()), span)?;
    let mut path_cache = NodePathCache::default();
    Ok(convert_xpath_result(
        result,
        &node_output_options,
        call,
        &mut path_cache,
    ))
}

/// Evaluate an XPath expression without allowing a panic in `sxd-xpath` to crash the plugin.
///
/// In particular, sxd-xpath 0.4.x can panic when an expression refers to an unregistered
/// namespace prefix. Keep the panic boundary narrow: parsing and result conversion remain outside
/// it, and ordinary XPath errors are still returned unchanged.
fn evaluate_xpath<'a>(
    xpath: &sxd_xpath::XPath,
    context: &Context<'a>,
    node: Node<'a>,
    span: Span,
) -> Result<sxd_xpath::Value<'a>, LabeledError> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        xpath.evaluate(context, node)
    })) {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(err)) => {
            Err(LabeledError::new("xpath query error").with_label(err.to_string(), span))
        }
        Err(_) => Err(LabeledError::new("xpath query error").with_label(
            "XPath evaluation failed unexpectedly; check that every namespace prefix is registered",
            span,
        )),
    }
}

fn convert_xpath_result<'a>(
    result: sxd_xpath::Value<'a>,
    node_output_options: &NodeOutputOptions,
    call: &EvaluatedCall,
    path_cache: &mut NodePathCache<'a>,
) -> Value {
    match result {
        sxd_xpath::Value::Boolean(b) => Value::bool(b, call.head),
        sxd_xpath::Value::Number(n) => Value::float(n, call.head),
        sxd_xpath::Value::String(s) => Value::string(s, call.head),
        sxd_xpath::Value::Nodeset(ns) => {
            let records: Vec<Value> = ns
                .document_order()
                .into_iter()
                .map(|n| node_to_record(n, node_output_options, call.head, path_cache))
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
    validate_xpath_queries(queries)?;

    if queries.is_empty() {
        return Ok(Value::record(Record::new(), call.head));
    }

    let node_output_options = NodeOutputOptions::from_call(call)?;
    let (package, context) = parse_xml_and_prepare_context(call, input, namespaces)?;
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

        let result = evaluate_xpath(&xpath, &context, Node::Root(document.root()), query.span())?;
        let mut path_cache = NodePathCache::default();

        results.insert(
            name.clone(),
            convert_xpath_result(result, &node_output_options, call, &mut path_cache),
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

fn parse_xml_and_prepare_context(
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

    const XML_NAMESPACE_URI: &str = "http://www.w3.org/XML/1998/namespace";

    // The `xml` prefix is reserved by the XML Namespaces specification. It must always
    // resolve to this URI, regardless of the user-provided namespace mappings.
    if let Some(xml_namespace) = namespaces.get("xml") {
        match xml_namespace {
            Value::String { val, .. } if val == XML_NAMESPACE_URI => {}
            Value::String { .. } => {
                return Err(LabeledError::new("invalid namespace mapping").with_label(
                    format!("the reserved `xml` prefix must map to `{XML_NAMESPACE_URI}`"),
                    xml_namespace.span(),
                ));
            }
            value => {
                return Err(LabeledError::new("invalid namespace mapping").with_label(
                    format!(
                        "expected a string URI for the reserved `xml` prefix, found {}",
                        value.get_type()
                    ),
                    value.span(),
                ));
            }
        }
    } else {
        // It's used in attributes like `xml:lang`, `xml:base`, etc.
        namespaces.insert("xml", Value::string(XML_NAMESPACE_URI, call.head));
    }

    // NB: `xmlns:whatever=` or `xmlns=` may look like an attribute, but XPath doesn't treat it as such.
    // Those are namespaces, and they are available through a separate axis (`namespace::`)
    // Thus we don't need to register a namespace for `xmlns` prefix.
    for (prefix, uri) in namespaces {
        context.set_namespace(prefix.as_str(), uri.into_string()?.as_str());
    }

    Ok((package, context))
}

fn node_to_record<'a>(
    n: Node<'a>,
    options: &NodeOutputOptions,
    span: Span,
    path_cache: &mut NodePathCache<'a>,
) -> Value {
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

    if options.attributes {
        let attributes = match n {
            Node::Element(element) => {
                let mut attributes = Record::new();
                for attribute in element.attributes() {
                    // Looking up a prefix by URI can pick a shadowed prefix from an ancestor.
                    let local = attribute.name().local_part();
                    let name = match attribute.preferred_prefix() {
                        Some(prefix) => format!("{prefix}:{local}"),
                        None => local.to_owned(),
                    };
                    attributes.push(name, Value::string(attribute.value(), span));
                }
                Value::record(attributes, span)
            }
            _ => Value::nothing(span),
        };
        record.push("attributes", attributes);
    }

    if options.path {
        record.push("path", Value::string(node_path(n, path_cache), span));
    }

    Value::record(record, span)
}

/// Build a readable XPath-like path to a node, such as `/root/item[2]/@id` or
/// `/root/p/text()[2]`.
///
/// Siblings selected by the same node test get a positional predicate only when there is more
/// than one of them, so common paths stay short while repeated nodes remain distinguishable.
/// Computed paths are cached for the duration of one query so each parent's children are only
/// scanned once.
fn node_path<'a>(node: Node<'a>, cache: &mut NodePathCache<'a>) -> String {
    if let Some(path) = cache.paths.get(&node) {
        return path.clone();
    }

    let Some(parent) = node.parent() else {
        return "/".to_string();
    };

    let parent_path = node_path(parent, cache);

    let segment = match node {
        Node::Attribute(_) => format!("@{}", node.prefixed_name().unwrap_or_default()),
        Node::Namespace(_) => format!("namespace::{}", node.prefixed_name().unwrap_or_default()),
        // Elements, text, comments and processing instructions: name all of the parent's
        // children at once, so their positions are counted in a single pass.
        _ => {
            cache_child_paths(parent, &parent_path, cache);
            return cache.paths.get(&node).cloned().unwrap_or_default();
        }
    };
    join_path(&parent_path, &segment)
}

fn join_path(parent: &str, segment: &str) -> String {
    if parent == "/" {
        format!("/{segment}")
    } else {
        format!("{parent}/{segment}")
    }
}

fn cache_child_paths<'a>(parent: Node<'a>, parent_path: &str, cache: &mut NodePathCache<'a>) {
    let mut counts: HashMap<(u8, String), usize> = HashMap::new();
    let mut children = Vec::new();

    for child in parent.children() {
        let Some(test) = node_test(child) else {
            continue;
        };
        *counts.entry(test.clone()).or_insert(0) += 1;
        children.push((child, test));
    }

    let mut seen: HashMap<(u8, String), usize> = HashMap::new();
    for (child, test) in children {
        let index = seen.entry(test.clone()).or_insert(0);
        *index += 1;
        let segment = if counts[&test] > 1 {
            format!("{}[{index}]", test.1)
        } else {
            test.1
        };
        cache.paths.insert(child, join_path(parent_path, &segment));
    }
}

/// Return a key identifying the node test used in a path, together with the segment base text.
/// Elements are identified by their prefixed name; other node kinds use their XPath function form.
fn node_test(node: Node<'_>) -> Option<(u8, String)> {
    match node {
        Node::Element(_) => Some((0, node.prefixed_name().unwrap_or_default())),
        Node::Text(_) => Some((1, "text()".to_string())),
        Node::Comment(_) => Some((2, "comment()".to_string())),
        Node::ProcessingInstruction(_) => Some((
            3,
            format!(
                "processing-instruction('{}')",
                node.prefixed_name().unwrap_or_default()
            ),
        )),
        Node::Root(_) | Node::Attribute(_) | Node::Namespace(_) => None,
    }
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
    attributes: bool,
    path: bool,
}

impl NodeOutputOptions {
    fn from_call(call: &EvaluatedCall) -> Result<Self, LabeledError> {
        let type_ = call.has_flag("output-type")?;
        let names = call.has_flag("output-names")?;
        let attributes = call.has_flag("output-attributes")?;
        let path = call.has_flag("output-path")?;
        // Keep string_value as the default when no output columns are requested.
        let string_value =
            call.has_flag("output-string-value")? || !(type_ || names || attributes || path);
        Ok(Self {
            string_value,
            type_,
            names,
            attributes,
            path,
        })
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
    fn output_attributes_keeps_prefixed_names_and_distinguishes_non_elements() {
        let span = Span::test_data();
        let call = EvaluatedCall::new(span).with_flag("output-attributes".into_spanned(span));
        let text = Value::test_string(
            r#"<root xmlns:a="urn:1"><group xmlns:b="urn:1"><item xmlns:b="urn:2" id="0" a:id="1" b:id="2">one</item><item/></group></root>"#,
        );
        let xpath = Value::string("//item | //text()", span).into_spanned(span);

        let actual = query(&call, &text, Some(xpath), None).expect("test should not fail");

        assert_eq!(
            actual,
            Value::test_list(vec![
                Value::test_record(record! { "attributes" => Value::test_record(record! {
                    "id" => Value::test_string("0"),
                    "a:id" => Value::test_string("1"),
                    "b:id" => Value::test_string("2"),
                }) }),
                Value::test_record(record! { "attributes" => Value::test_nothing() }),
                Value::test_record(record! { "attributes" => Value::test_record(record! {}) }),
            ])
        );
    }

    #[test]
    fn output_path_adds_paths_for_nodes() {
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![(
                "output-path".to_string().into_spanned(Span::test_data()),
                Some(Value::test_bool(true)),
            )],
        };

        let text = Value::test_string(
            r#"<?xml version="1.0" encoding="UTF-8"?><root><item id="a">one</item><item id="b">two</item><p>Hello <b>x</b> world</p><!--note--><!--note2--><?pi one?><?pi two?></root>"#,
        );
        let spanned_str: Spanned<Value> = Spanned {
            item: Value::string(
                "/ | //item | //p | //b | //@id | //text() | //comment() | //processing-instruction()",
                Span::test_data(),
            ),
            span: Span::test_data(),
        };

        let actual = query(&call, &text, Some(spanned_str), None).expect("test should not fail");

        let expected = Value::test_list(vec![
            Value::test_record(record! { "path" => Value::test_string("/") }),
            Value::test_record(record! { "path" => Value::test_string("/root/item[1]") }),
            Value::test_record(record! { "path" => Value::test_string("/root/item[1]/@id") }),
            Value::test_record(record! { "path" => Value::test_string("/root/item[1]/text()") }),
            Value::test_record(record! { "path" => Value::test_string("/root/item[2]") }),
            Value::test_record(record! { "path" => Value::test_string("/root/item[2]/@id") }),
            Value::test_record(record! { "path" => Value::test_string("/root/item[2]/text()") }),
            Value::test_record(record! { "path" => Value::test_string("/root/p") }),
            Value::test_record(record! { "path" => Value::test_string("/root/p/text()[1]") }),
            Value::test_record(record! { "path" => Value::test_string("/root/p/b") }),
            Value::test_record(record! { "path" => Value::test_string("/root/p/b/text()") }),
            Value::test_record(record! { "path" => Value::test_string("/root/p/text()[2]") }),
            Value::test_record(record! { "path" => Value::test_string("/root/comment()[1]") }),
            Value::test_record(record! { "path" => Value::test_string("/root/comment()[2]") }),
            Value::test_record(record! {
                "path" => Value::test_string("/root/processing-instruction('pi')[1]")
            }),
            Value::test_record(record! {
                "path" => Value::test_string("/root/processing-instruction('pi')[2]")
            }),
        ]);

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

        let valid_span = Span::new(0, 3);
        let invalid_span = Span::new(10, 14);

        let queries = record! {
            "valid" => Value::string("//a", valid_span),
            "invalid" => Value::string("//*[", invalid_span),
        };

        let error = super::execute_multiple_xpath_queries(&call, &text, &queries, None)
            .expect_err("invalid XPath should fail");

        assert_eq!(error.labels[0].span, invalid_span);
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
        let call = EvaluatedCall {
            head: Span::test_data(),
            positional: vec![],
            named: vec![],
        };

        let text = Value::test_string("<root/>");
        let invalid_span = Span::new(10, 12);

        let queries = record! {
            "valid" => Value::test_string("//a"),
            "invalid" => Value::int(42, invalid_span),
        };

        let error = super::execute_multiple_xpath_queries(&call, &text, &queries, None)
            .expect_err("non-string query values should be rejected");

        assert_eq!(error.labels[0].span, invalid_span);
    }

    #[test]
    fn multiple_queries_respect_output_options() {
        let span = Span::test_data();
        let call = EvaluatedCall::new(span)
            .with_flag("output-type".into_spanned(span))
            .with_flag("output-string-value".into_spanned(span))
            .with_flag("output-path".into_spanned(span));

        let text =
            Value::test_string("<root><item id=\"1\">one</item><item id=\"2\">two</item></root>");

        let queries = record! {
            "items" => Value::test_string("//item"),
        };

        let actual = super::execute_multiple_xpath_queries(&call, &text, &queries, None)
            .expect("queries should succeed");

        let expected = Value::test_record(record! {
            "items" => Value::test_list(vec![
                Value::test_record(record! {
                    "string_value" => Value::test_string("one"),
                    "type" => Value::test_string("element"),
                    "path" => Value::test_string("/root/item[1]"),
                }),
                Value::test_record(record! {
                    "string_value" => Value::test_string("two"),
                    "type" => Value::test_string("element"),
                    "path" => Value::test_string("/root/item[2]"),
                }),
            ]),
        });

        assert_eq!(actual, expected);
    }

    #[test]
    fn undefined_namespace_prefix_returns_error_instead_of_panicking() {
        let span = Span::test_data();
        let call = EvaluatedCall::new(span);
        let text = Value::test_string("<root><item>one</item></root>");
        let xpath = Value::string("//missing:item", span).into_spanned(span);

        let error = query(&call, &text, Some(xpath), None)
            .expect_err("an undefined namespace prefix should be reported as an error");

        assert_eq!(error.labels[0].span, span);
    }

    #[test]
    fn reserved_xml_namespace_cannot_be_overridden() {
        let span = Span::test_data();
        let call = EvaluatedCall::new(span);
        let text = Value::test_string(r#"<root><item xml:lang="en"/></root>"#);
        let xpath = Value::string("string(//item/@xml:lang)", span).into_spanned(span);
        let namespaces = record! {
            "xml" => Value::test_string("urn:not-the-xml-namespace"),
        };

        let error = query(&call, &text, Some(xpath), Some(namespaces))
            .expect_err("the reserved xml prefix must not be remapped");

        assert_eq!(error.labels[0].span, span);
    }
}
