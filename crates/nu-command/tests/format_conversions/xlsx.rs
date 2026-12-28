use nu_test_support::prelude::*;

#[test]
fn from_excel_file_to_table() -> Result {
    let code = "
        open sample_data.xlsx
        | get SalesOrders
        | get 3
        | get Rep
    ";
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("Gill")
}

#[test]
fn from_excel_file_to_table_select_sheet() -> Result {
    let code = r#"
        open sample_data.xlsx --raw
        | from xlsx --sheets ["SalesOrders"]
        | columns
        | get 0
    "#;
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("SalesOrders")
}

#[test]
fn from_excel_file_to_date() -> Result {
    let code = r#"
        open sample_data.xlsx
        | get SalesOrders.3.OrderDate
        | format date "%Y-%m-%d"
    "#;
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("2018-02-26")
}

#[test]
fn fill_in_missing_headers() -> Result {
    let code = "
        open sample_headers.xlsx
        | get Sheet1
        | columns
    ";
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(vec!["header0", "column1", "header2", "column3"])
}

#[test]
fn from_excel_prefer_integers_whole_number_float_becomes_int() -> Result {
    let code = "
        open sample_data.xlsx --raw
        | from xlsx --prefer-integers
        | get SalesOrders.Units
        | first
        | describe
    ";
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("int")
}

#[test]
fn from_excel_prefer_integers_non_whole_float_stays_float() -> Result {
    let code = "
        open sample_data.xlsx --raw
        | from xlsx --prefer-integers
        | get SalesOrders.Total
        | first
        | describe
    ";
    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("float")
}

#[test]
fn const_from_xlsx() -> Result {
    let bytes = std::fs::read(FIXTURES.join("formats").join("sample_headers.xlsx"))
        .expect("sample_headers.xlsx fixture should exist");
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let code = format!(
        "const book = 0x[{hex}] | from xlsx --sheets [Sheet1] --prefer-integers; $book.Sheet1 | columns"
    );
    test()
        .run(code)
        .expect_value_eq(vec!["header0", "column1", "header2", "column3"])?;

    let err = test()
        .run("const x = 0x[00] | from xlsx; 'unused'")
        .expect_parse_error()?;
    assert!(matches!(err, ParseError::ParseTimeEval { .. }));
    Ok(())
}
