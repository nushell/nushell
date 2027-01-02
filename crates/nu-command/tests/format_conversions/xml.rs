use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn table_to_xml_text_and_from_xml_text_back_into_table() -> Result {
    let code = "
        open jt.xml
        | to xml
        | from xml
        | get content
        | where tag == channel
        | get content
        | flatten
        | where tag == item
        | get content
        | flatten
        | where tag == guid
        | get 0.attributes.isPermaLink
    ";

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("true")
}

#[test]
fn to_xml_error_unknown_column() -> Result {
    let code = "{tag: a bad_column: b} | to xml";

    let err = test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_shell_error()?;
    let ShellError::CantConvert {
        help: Some(help), ..
    } = err
    else {
        return Err(err.into());
    };
    assert_contains("Invalid column \"bad_column\"", help);
    Ok(())
}

#[test]
fn to_xml_error_no_tag() -> Result {
    let code = "{attributes: {a: b c: d}} | to xml";

    let err = test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_shell_error()?;
    let ShellError::CantConvert {
        help: Some(help), ..
    } = err
    else {
        return Err(err.into());
    };
    assert_contains("Tag missing", help);
    Ok(())
}

#[test]
fn to_xml_error_tag_not_string() -> Result {
    let code = "{tag: 1 attributes: {a: b c: d}} | to xml";

    let err = test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_shell_error()?;
    let ShellError::CantConvert {
        help: Some(help), ..
    } = err
    else {
        return Err(err.into());
    };
    assert_contains("not a string", help);
    Ok(())
}

#[rstest]
#[case::default_escape("")]
#[case::partial_escape("--partial-escape")]
fn to_xml_attribute_whitespace_round_trip(#[case] flag: &str) -> Result {
    let code = format!(
        r#"{{tag: a, attributes: {{x: "a\tb\r\nc & d"}}}} | to xml {flag} | from xml | get attributes.x"#
    );
    test().run(code).expect_value_eq("a\tb\r\nc & d")
}

#[rstest]
#[case::text(r#"{tag: a, content: ["a\u{1}b"]} | to xml"#)]
#[case::attribute(r#"{tag: a, attributes: {x: "\u{0}"}} | to xml --partial-escape"#)]
#[case::noncharacter(r#"{tag: a, content: ["\u{ffff}"]} | to xml"#)]
fn to_xml_rejects_forbidden_characters(#[case] code: &str) -> Result {
    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::CantConvert { to_type, .. } if to_type == "XML"));
    Ok(())
}

#[test]
fn to_xml_partial_escape() -> Result {
    let code = r#"
        {
            tag: a
            attributes: { a: "'a'\\" }
            content: [ `"'"qwe\` ]
        } | to xml --partial-escape
    "#;

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(r#"<a a="'a'\">"'"qwe\</a>"#)
}

#[rstest]
#[case::empty("?")]
#[case::reserved("?xml")]
#[case::mixed_case("?XmL")]
#[case::with_space("?two words")]
fn to_xml_rejects_invalid_pi_targets(#[case] tag: &str) -> Result {
    let code = format!("{{tag: root content: [{{tag: '{tag}'}}]}} | to xml");
    let err = test().run(code).expect_shell_error()?;
    assert!(matches!(err, ShellError::CantConvert { to_type, .. } if to_type == "XML"));
    Ok(())
}

#[test]
fn to_xml_accepts_xml_stylesheet_pi() -> Result {
    test()
        .run("{tag: root content: [{tag: '?xml-stylesheet'}]} | to xml")
        .expect_value_eq("<root><?xml-stylesheet?></root>")
}

#[test]
fn to_xml_pi_without_content_has_no_space() -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run("{tag: root content: [{tag: '?qwe'}]} | to xml")
        .expect_value_eq("<root><?qwe?></root>")
}

#[test]
fn to_xml_pi_comment_not_escaped() -> Result {
    // PI and comment content should not be escaped
    let code = r#"
        {
            tag: a
            content: [
                {tag: ?qwe content: `"'<>&`}
                {tag: ! content: `"'<>&`}
            ]
        } | to xml
    "#;

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(r#"<a><?qwe "'<>&?><!--"'<>&--></a>"#)
}

#[test]
fn to_xml_self_closed() -> Result {
    let code = "
        {
            tag: root
            content: [
                [tag attributes content];
                [a null null]
                [b {e: r} null]
                [c {t: y} []]
            ]
        } | to xml --self-closed
    ";

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(r#"<root><a/><b e="r"/><c t="y"/></root>"#)
}

#[test]
fn to_xml_negative_indentation() -> Result {
    test()
        .run("{tag: a} | to xml --indent -1")
        .expect_error_code_eq("nu::shell::needs_positive_value")
}

#[test]
fn from_xml_to_xml_round_trips_default_namespace_and_xml_prefix() -> Result {
    let code = r#"
        '<svg xmlns="http://www.w3.org/2000/svg" width="1"><text xml:space="preserve">a</text></svg>'
        | from xml --namespaces
        | to xml
    "#;

    test()
        .run(code)
        .expect_value_eq(r#"<svg xmlns="http://www.w3.org/2000/svg" width="1"><text xml:space="preserve">a</text></svg>"#)
}

#[test]
fn from_xml_to_xml_round_trips_prefixed_rss_element() -> Result {
    let code = r#"
        '<rss xmlns:dc="http://purl.org/dc/elements/1.1/"><item><dc:creator>x</dc:creator></item></rss>'
        | from xml --namespaces
        | to xml
    "#;

    test()
        .run(code)
        .expect_value_eq(r#"<rss xmlns:dc="http://purl.org/dc/elements/1.1/"><item><dc:creator>x</dc:creator></item></rss>"#)
}

#[test]
fn from_xml_to_xml_keeps_default_namespace_element_unprefixed() -> Result {
    let code = r#"
        '<a xmlns:p="u" xmlns="u"><b>t</b></a>'
        | from xml --namespaces
        | to xml
    "#;

    test()
        .run(code)
        .expect_value_eq(r#"<a xmlns:p="u" xmlns="u"><b>t</b></a>"#)
}

#[test]
fn from_xml_to_xml_keeps_attribute_prefix_when_default_namespace_is_also_bound() -> Result {
    let code = r#"
        '<a xmlns="u" xmlns:p="u"><p:b p:k="1">t</p:b></a>'
        | from xml --namespaces
        | to xml
    "#;

    test()
        .run(code)
        .expect_value_eq(r#"<a xmlns="u" xmlns:p="u"><p:b p:k="1">t</p:b></a>"#)
}

#[test]
fn from_xml_to_xml_regression_prefixed_then_default_child() -> Result {
    let code = r#"
        '<a xmlns:p="u"><p:b>t</p:b><c xmlns="u"></c></a>'
        | from xml --namespaces
        | to xml
    "#;

    test()
        .run(code)
        .expect_value_eq(r#"<a xmlns:p="u"><p:b>t</p:b><c xmlns="u"></c></a>"#)
}

#[test]
fn from_xml_default_output_drops_prefixes_and_declarations() -> Result {
    let code = r#"
        '<svg xmlns="http://www.w3.org/2000/svg" width="1"><text xml:space="preserve">a</text></svg>'
        | from xml
        | to xml
    "#;

    test()
        .run(code)
        .expect_value_eq(r#"<svg width="1"><text space="preserve">a</text></svg>"#)
}

#[test]
fn from_xml_default_output_uses_local_tag_names() -> Result {
    let code = r#"
        '<rss xmlns:dc="http://purl.org/dc/elements/1.1/"><item><dc:creator>x</dc:creator></item></rss>'
        | from xml
        | to xml
    "#;

    test()
        .run(code)
        .expect_value_eq("<rss><item><creator>x</creator></item></rss>")
}

#[test]
fn from_xml_namespaces_keeps_svg_prefix_when_uri_is_also_default() -> Result {
    let code = r#"
        '<svg xmlns="http://www.w3.org/2000/svg" xmlns:svg="http://www.w3.org/2000/svg"><svg:rect width="1"/></svg>'
        | from xml --namespaces
        | to xml
    "#;

    test()
        .run(code)
        .expect_value_eq(r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:svg="http://www.w3.org/2000/svg"><svg:rect width="1"></svg:rect></svg>"#)
}

#[test]
fn from_xml_namespaces_filter_matches_written_prefixed_tag() -> Result {
    let code = r#"
        '<xs:schema xmlns="http://www.w3.org/2001/XMLSchema" xmlns:xs="http://www.w3.org/2001/XMLSchema"><xs:element name="note" type="xs:string"/></xs:schema>'
        | from xml --namespaces
        | get content
        | where tag == 'xs:element'
        | length
    "#;

    test().run(code).expect_value_eq(1)
}

#[test]
fn from_xml_namespaces_round_trips_second_prefix_for_same_uri() -> Result {
    let code = r#"
        '<a xmlns:p="u" xmlns:q="u"><q:b q:k="1"/></a>'
        | from xml --namespaces
        | to xml
    "#;

    test()
        .run(code)
        .expect_value_eq(r#"<a xmlns:p="u" xmlns:q="u"><q:b q:k="1"></q:b></a>"#)
}

#[test]
fn from_xml_namespaces_round_trips_prefix_bound_on_ancestor() -> Result {
    let code = r#"
        '<a xmlns:dc="X"><b xmlns:x="X"><dc:t/></b></a>'
        | from xml --namespaces
        | to xml
    "#;

    test()
        .run(code)
        .expect_value_eq(r#"<a xmlns:dc="X"><b xmlns:x="X"><dc:t></dc:t></b></a>"#)
}

#[rstest]
#[case::comment_with_dashes("!", "a--b", "Comments can not contain")]
#[case::comment_ending_in_dash("!", "a-", "Comments can not contain")]
#[case::pi_with_end_marker("?pi", "a?>b", "PIs can not contain")]
#[case::pi_target_with_end_marker("?pi?>x", "", "PIs can not contain")]
fn to_xml_error_content_that_ends_the_entry(
    #[case] tag: &str,
    #[case] content: &str,
    #[case] expected: &str,
) -> Result {
    let code = format!("{{tag: a, content: [{{tag: '{tag}', content: '{content}'}}]}} | to xml");

    let err = test().run(code).expect_shell_error()?;
    let ShellError::CantConvert {
        help: Some(help), ..
    } = err
    else {
        return Err(err.into());
    };
    assert_contains(expected, help);
    Ok(())
}

#[test]
fn to_xml_single_dashes_in_comment_round_trip() -> Result {
    let code = "
        {tag: a, content: [{tag: '!', content: '-a - b'}]}
        | to xml
        | from xml --keep-comments
        | get content.0.content
    ";

    test().run(code).expect_value_eq("-a - b")
}

#[test]
fn from_xml_keeps_comment_and_pi_nodes() -> Result {
    let code = "'<r><?pi some val?><!-- c --></r>' | from xml --keep-comments --keep-pi | to nuon";

    test().run(code).expect_value_eq(
        r#"{tag: r, attributes: {}, content: [[tag, attributes, content]; ["?pi", null, "some val"], ["!", null, " c "]]}"#,
    )
}

#[rstest]
#[case::void_element("{tag: p, content: [a {tag: br} b]}", "<p>a<br>b</p>")]
#[case::empty_element("{tag: p}", "<p></p>")]
#[case::raw_text(
    "{tag: script, content: ['1 < 2 && 3']}",
    "<script>1 < 2 && 3</script>"
)]
#[case::escaped_text(
    "{tag: p, content: [\"1 < 2 && it's\"]}",
    "<p>1 &lt; 2 &amp;&amp; it's</p>"
)]
#[case::document(
    "{tag: html, content: [{tag: body}]}",
    "<!DOCTYPE html><html><body></body></html>"
)]
// HTML ignores the first line break in `pre`.
#[case::line_break("{tag: pre, content: [\"\\nx\"]}", "<pre>\n\nx</pre>")]
#[case::svg(
    "{tag: svg, content: [{tag: style, content: ['a < b']}]}",
    "<svg><style>a &lt; b</style></svg>"
)]
// `link` has no end tag in HTML, but in SVG it does.
#[case::html_in_svg(
    "{tag: svg, content: [{tag: foreignObject, content: [{tag: br}]} {tag: link}]}",
    "<svg><foreignObject><br></foreignObject><link></link></svg>"
)]
#[case::uppercase_names(
    "{tag: P, content: [{tag: BR} {tag: STYLE, content: ['a > b']}]}",
    "<P><BR><STYLE>a > b</STYLE></P>"
)]
#[case::noscript(
    "{tag: noscript, content: [{tag: br} 'a < b']}",
    "<noscript><br>a &lt; b</noscript>"
)]
#[case::attribute_whitespace(
    r#"{tag: p, attributes: {title: "a\tb\nc"}}"#,
    "<p title=\"a\tb\nc\"></p>"
)]
fn to_xml_html(#[case] input: &str, #[case] expected: &str) -> Result {
    test()
        .run(format!("{input} | to xml --html"))
        .expect_value_eq(expected)
}

#[rstest]
#[case::void_element_with_content("{tag: br, content: [x]} | to xml --html")]
#[case::end_tag_in_raw_text("{tag: script, content: ['</SCRIPT>']} | to xml --html")]
#[case::split_end_tag("{tag: script, content: ['</scr' 'ipt>']} | to xml --html")]
#[case::element_in_raw_text("{tag: style, content: [{tag: b}]} | to xml --html")]
#[case::element_in_text("{tag: textarea, content: [{tag: b}]} | to xml --html")]
#[case::comment_that_ends_early("{tag: p, content: [{tag: '!', content: '>a'}]} | to xml --html")]
#[case::end_tag_in_noscript_comment(
    "{tag: noscript, content: [{tag: '!', content: '</noscript>'}]} | to xml --html"
)]
#[case::end_tag_in_noscript_style(
    "{tag: noscript, content: [{tag: p, content: [{tag: style, content: ['</NOSCRIPT>']}]}]} | to xml --html"
)]
#[case::processing_instruction("{tag: p, content: [{tag: '?a', content: b}]} | to xml --html")]
fn to_xml_html_impossible(#[case] code: &str) -> Result {
    test()
        .run(code)
        .expect_error_code_eq("nu::shell::cant_convert")
}

#[rstest]
#[case::indent("--indent 2")]
#[case::self_closed("--self-closed")]
fn to_xml_html_incompatible_flags(#[case] flag: &str) -> Result {
    test()
        .run(format!("{{tag: p}} | to xml --html {flag}"))
        .expect_error_code_eq("nu::shell::incompatible_parameters")
}

#[test]
fn to_xml_html_content_type() -> Result {
    test()
        .run("{tag: p} | to xml --html | metadata | get content_type")
        .expect_value_eq("text/html")
}

#[test]
fn const_to_and_from_xml() -> Result {
    test()
        .run("const text = {tag: note, content: [{tag: item}]} | to xml --self-closed; const data = $text | from xml; $data.content.0.tag")
        .expect_value_eq("item")?;

    test()
        .run("const data = '<r xmlns:dc=\"http://example.com\"><dc:t>hi</dc:t></r>' | from xml --namespaces; $data.content.0.tag")
        .expect_value_eq("dc:t")
}

#[rstest]
#[case::invalid_xml("const x = '<note>' | from xml; 'unused'")]
#[case::negative_indent("const x = {tag: a} | to xml --indent (-1); 'unused'")]
fn const_xml_errors_fail_at_parse_time(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::ParseTimeEval { .. }));
    Ok(())
}
