use nu_test_support::prelude::*;
use rstest::rstest;
use std::io::{Cursor, Read};

#[test]
fn from_ods_file_to_table() -> Result {
    let code = "
        open sample_data.ods --raw
        | from ods --noheaders
        | get SalesOrders
        | get 4
        | get column2
    ";
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("Gill")
}

#[test]
fn from_ods_file_to_table_select_sheet() -> Result {
    let code = r#"
        open sample_data.ods --raw
        | from ods --sheets ["SalesOrders"]
        | columns
        | get 0
    "#;
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("SalesOrders")
}

#[test]
fn from_ods_file_to_table_select_sheet_with_annotations() -> Result {
    let code = r#"
        open sample_data_with_annotation.ods --raw
        | from ods --sheets ["SalesOrders"] --noheaders
        | get SalesOrders
        | get column4
        | get 0
    "#;

    // The Units column in the sheet SalesOrders has an annotation and should be ignored.
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("Units")
}

#[test]
fn from_ods_file_to_table_select_sheet_with_header() -> Result {
    let code = r#"
        open sample_data_with_annotation.ods --raw
        | from ods --sheets ["SalesOrders"]
        | get SalesOrders
        | get Units
        | get 0
    "#;

    // The Units column in the sheet SalesOrders has an annotation and should be ignored.
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(95.00)
}

#[test]
fn from_ods_renames_repeated_headers_without_overwriting_existing_names() -> Result {
    let code = "
        [[a b c d e]; [x x x_1 null column3] [1 2 3 4 5]]
        | to ods --noheaders
        | from ods --prefer-integers
        | get Sheet1.0
    ";
    test().run(code).expect_value_eq(test_value!({
        "x": 1, "x_2": 2, "x_1": 3, "column3": 4, "column3_1": 5
    }))
}

#[test]
fn table_to_ods_and_back_with_prefer_integers() -> Result {
    let code = "
        [[name count score]; [Alice 3 9.5] [Bob 7 8.25]]
        | to ods
        | from ods --prefer-integers
    ";
    test().run(code).expect_value_eq(test_value!({
        "Sheet1": [
            { "name": "Alice", "count": 3, "score": 9.5 },
            { "name": "Bob", "count": 7, "score": 8.25 },
        ]
    }))
}

#[test]
fn table_to_ods_custom_sheet_name() -> Result {
    let code = "
        [[item qty]; [Pen 12]]
        | to ods --sheet Inventory
        | from ods --prefer-integers
    ";
    test().run(code).expect_value_eq(test_value!({
        "Inventory": [
            { "item": "Pen", "qty": 12 },
        ]
    }))
}

#[test]
fn multi_sheet_record_to_ods_and_back() -> Result {
    let code = "
        {
            Orders: [[id item]; [1 Pencil] [2 Binder]],
            Summary: [[count active]; [2 true]],
        }
        | to ods
        | from ods --prefer-integers
    ";
    test().run(code).expect_value_eq(test_value!({
        "Orders": [
            { "id": 1, "item": "Pencil" },
            { "id": 2, "item": "Binder" },
        ],
        "Summary": [
            { "count": 2, "active": true },
        ]
    }))
}

#[test]
fn single_record_to_ods_and_back() -> Result {
    let code = "
        {name: 'Nushell', stars: 100, active: true}
        | to ods --sheet Info
        | from ods --prefer-integers
    ";
    test().run(code).expect_value_eq(test_value!({
        "Info": [
            { "name": "Nushell", "stars": 100, "active": true },
        ]
    }))
}

#[test]
fn fixture_ods_round_trips() -> Result {
    let code = "
        let original = open sample_data.ods
        let roundtrip = $original | to ods | from ods
        ($roundtrip | get SalesOrders) == ($original | get SalesOrders)
    ";
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(true)
}

#[test]
fn to_ods_noheaders_and_columns() -> Result {
    test()
        .run("[[a b c]; [1 2 3] [4 5 6]] | to ods --columns [c a] | from ods --prefer-integers")
        .expect_value_eq(test_value!({
            "Sheet1": [
                { "c": 3, "a": 1 },
                { "c": 6, "a": 4 },
            ]
        }))?;

    test()
        .run("[[a b]; [1 2]] | to ods --noheaders | from ods --noheaders --prefer-integers")
        .expect_value_eq(test_value!({
            "Sheet1": [
                { "column0": 1, "column1": 2 },
            ]
        }))?;

    test()
        .run("[[a]; [1]] | to ods --columns [a missing] | from ods --prefer-integers")
        .expect_value_eq(test_value!({
            "Sheet1": [
                { "a": 1, "missing": () },
            ]
        }))?;

    test()
        .run("[] | to ods --columns [a b] | from ods --noheaders")
        .expect_value_eq(test_value!({
            "Sheet1": [
                { "column0": "a", "column1": "b" },
            ]
        }))
}

#[test]
fn to_ods_heterogeneous_and_stream_inputs() -> Result {
    let code = "
        1..3
        | each {|i| if $i == 1 { {a: $i} } else { {a: $i, b: ($i * 10)} } }
        | to ods
        | from ods --prefer-integers
    ";
    test().run(code).expect_value_eq(test_value!({
        "Sheet1": [
            { "a": 1, "b": () },
            { "a": 2, "b": 20 },
            { "a": 3, "b": 30 },
        ]
    }))
}

#[test]
fn to_ods_empty_inputs() -> Result {
    test()
        .run("[] | to ods | from ods")
        .expect_value_eq(test_value!({ "Sheet1": [] }))?;

    test()
        .run("{} | to ods | from ods")
        .expect_value_eq(test_value!({ "Sheet1": [] }))?;

    test()
        .run("{First: [], Second: []} | to ods | from ods")
        .expect_value_eq(test_value!({ "First": [], "Second": [] }))
}

#[test]
fn ods_round_trips_long_and_negative_durations() -> Result {
    let code = "
        let shifts = [[hours]; [23hr] [24hr] [36hr] [-30min] [(-24hr - 1ns)]]
        ($shifts | to ods | from ods | get Sheet1) == $shifts
    ";
    test().run(code).expect_value_eq(true)
}

#[test]
fn to_ods_cell_types_and_string_whitespace_round_trip() -> Result {
    let code = r#"
        let input = [[
            empty_str null_col flag num flt size glob_col path_col dur dt_day dt_full spaces tabs multiline xml_chars unicode
        ]; [
            "" null false -42 3.5 2kib ("*.rs" | into glob) ($.a.0) (1hr + 2min + 3.5sec) 2024-02-29 2024-02-29T13:45:30.25 "  a   b  " "x\ty" "line1\nline2\n" "<tag & \"attr\" 'q'>" "café 日本 🎉"
        ]]
        let out = ($input | to ods | from ods --prefer-integers | get Sheet1.0)
        {
            empty_str: ($out.empty_str == ""),
            null_col: ($out.null_col == null),
            flag: ($out.flag == false),
            num: ($out.num == -42),
            flt: ($out.flt == 3.5),
            size: ($out.size == 2048),
            glob_col: ($out.glob_col == "*.rs"),
            path_col: ($out.path_col == "$.a.0"),
            dur: ($out.dur == (1hr + 2min + 3sec + 500ms)),
            dt_day: ($out.dt_day == 2024-02-29),
            dt_full: ($out.dt_full == 2024-02-29T13:45:30.25),
            spaces: ($out.spaces == "  a   b  "),
            tabs: ($out.tabs == "x\ty"),
            multiline: ($out.multiline == "line1\nline2\n"),
            xml_chars: ($out.xml_chars == "<tag & \"attr\" 'q'>"),
            unicode: ($out.unicode == "café 日本 🎉"),
        }
    "#;
    test().run(code).expect_value_eq(test_value!({
        empty_str: true,
        null_col: true,
        flag: true,
        num: true,
        flt: true,
        size: true,
        glob_col: true,
        path_col: true,
        dur: true,
        dt_day: true,
        dt_full: true,
        spaces: true,
        tabs: true,
        multiline: true,
        xml_chars: true,
        unicode: true,
    }))
}

#[test]
fn to_ods_writes_valid_odf_zip_structure() -> Result {
    let bytes: Vec<u8> = test().run("[[a]; [1]] | to ods")?;
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).expect("valid zip archive");

    // `mimetype` must be the first archive entry and stored uncompressed per ODF 1.2.
    {
        let mut mimetype = archive.by_index(0).expect("first entry");
        assert_eq!(mimetype.name().expect("entry name"), "mimetype");
        assert_eq!(mimetype.compression(), zip::CompressionMethod::Stored);
        let mut content = String::new();
        mimetype
            .read_to_string(&mut content)
            .expect("utf-8 mimetype");
        assert_eq!(content, "application/vnd.oasis.opendocument.spreadsheet");
    }

    for required in [
        "META-INF/manifest.xml",
        "content.xml",
        "styles.xml",
        "meta.xml",
    ] {
        assert!(
            archive.by_name(required).is_ok(),
            "missing required ODF entry {required}"
        );
    }

    Ok(())
}

#[test]
fn to_ods_strips_ansi_and_invalid_xml_control_chars() -> Result {
    let bytes: Vec<u8> = test().run(
        r#"
            let sheet = $"(ansi red)Sheet\u{1}One(ansi reset)"
            let header = $"(ansi green)col\u{1}Name(ansi reset)"
            let cell = $"(ansi red)left\t(ansi green)right(ansi reset)\u{1}\u{FFFF}"
            { ($sheet): [{ ($header): $cell }] } | to ods
        "#,
    )?;

    let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).expect("valid zip archive");
    let mut content_xml = String::new();
    archive
        .by_name("content.xml")
        .expect("content.xml entry")
        .read_to_string(&mut content_xml)
        .expect("utf-8 content.xml");

    roxmltree::Document::parse(&content_xml).expect("strict XML 1.0 valid content.xml");
    assert!(content_xml.contains(r#"table:name="SheetOne""#));
    assert!(!content_xml.contains('\x1b'));

    test()
        .run_with_data("from ods", Value::test_binary(bytes))
        .expect_value_eq(test_value!({
            "SheetOne": [
                { "colName": "left\tright" },
            ]
        }))
}

#[test]
fn to_ods_error_cases() -> Result {
    let parse_err = test().run("'hello' | to ods").expect_parse_error()?;
    assert!(matches!(parse_err, ParseError::InputMismatch(..)));

    for bad_runtime in [
        "echo [{a: 1} 2] | to ods",
        "[[a]; [[1 2]]] | to ods",
        "[[a]; [{b: 1}]] | to ods",
        "[[a]; [(1..3)]] | to ods",
        "[[a]; [{|| 1}]] | to ods",
        "[[a]; [0x[01]]] | to ods",
        "{Sheet1: [[a]; [1]], bad: 42} | to ods",
        "{Sheet1: [[a]; [1]]} | to ods --sheet Foo",
        "[[a]; [1]] | to ods --sheet ''",
        r#"[[a]; [1]] | to ods --sheet "\u{1}""#,
        r#"[[a]; [1]] | to ods --sheet $"(ansi red)""#,
        "[[a]; [1]] | to ods --sheet 'a/b'",
        "[[a]; [1]] | to ods --sheet \"'quoted'\"",
        "{\"a:b\": [[a]; [1]]} | to ods",
        "{\"\": [[a]; [1]]} | to ods",
        r#"{"\u{1}": [[a]; [1]]} | to ods"#,
        r#"{"\u{1}a": [[a]; [1]], a: [[a]; [2]]} | to ods"#,
        "[[a b]; [1 2]] | to ods --noheaders --columns [b b]",
        r#"[[a b]; [1 2]] | to ods --columns [$"(ansi red)b" b]"#,
    ] {
        test().run(bad_runtime).expect_shell_error()?;
    }

    let dup_err = test()
        .run("[[a b]; [1 2]] | to ods --columns [b b]")
        .expect_shell_error()?;
    assert!(matches!(
        dup_err,
        nu_protocol::ShellError::IncorrectValue { ref msg, .. }
            if msg == "duplicate column name 'b'"
    ));

    Ok(())
}

#[test]
fn const_to_and_from_ods() -> Result {
    test()
        .run("const bin = [[a b]; [1 2]] | to ods --sheet Data; const book = $bin | from ods --sheets [Data] --prefer-integers; $book.Data.0.b")
        .expect_value_eq(2)?;

    test()
        .run("const bin = [[a b]; [1 2]] | to ods --noheaders; const book = $bin | from ods --noheaders --prefer-integers; $book.Sheet1.0.column1")
        .expect_value_eq(2)
}

#[rstest]
#[case::invalid_ods("const x = 0x[00] | from ods; 'unused'")]
#[case::duplicate_columns("const x = [[a b]; [1 2]] | to ods --columns [a a]; 'unused'")]
fn const_ods_errors_fail_at_parse_time(#[case] code: &str) -> Result {
    let err = test().run(code).expect_parse_error()?;
    assert!(matches!(err, ParseError::ParseTimeEval { .. }));
    Ok(())
}
