use nu_test_support::prelude::*;
use rstest::rstest;

const ON: &str = "\x1b[41;39m";
const OFF: &str = "\x1b[0m";

fn run_with_colors(code: &str) -> Result<String> {
    test().run(format!("$env.config.use_ansi_coloring = true; {code}"))
}

#[rstest]
#[case::list("[hello] | find ell | table")]
#[case::table("[[a b]; [hello x]] | find ell | table")]
#[case::expanded("[[a]; [{b: [hello]}]] | find ell | table --expand")]
#[case::record("[{a: hello}] | find ell | first | table")]
#[case::string("'hello' | find ell | table")]
#[case::after_other_filters("[[a b]; [hello x]] | find ell | first 1 | sort-by a | table")]
#[case::text_with_content_type("{a: hello} | to json --raw | find ell | table")]
#[case::colored_input("[$'(ansi blue)hello(ansi reset)'] | find ell | table")]
#[nu_test_support::test]
fn highlights_matches(#[case] code: &str) -> Result {
    let shown = run_with_colors(code)?;
    assert!(shown.contains(&format!("{ON}ell{OFF}")), "{shown:?}");
    Ok(())
}

#[test]
fn highlights_only_searched_columns() -> Result {
    let shown = run_with_colors("[[a b]; [moe moe]] | find moe --columns [a] | table")?;
    assert_eq!(shown.matches(ON).count(), 1, "{shown:?}");
    Ok(())
}

#[test]
fn highlights_only_last_match_with_rfind() -> Result {
    let shown = run_with_colors("'moe and moe' | find --rfind moe | table")?;
    assert!(shown.contains("moe and "), "{shown:?}");
    assert_eq!(shown.matches(ON).count(), 1, "{shown:?}");
    Ok(())
}

#[rstest]
#[case::without_colors("$env.config.use_ansi_coloring = false; [hello] | find ell | table")]
#[case::converted("$env.config.use_ansi_coloring = true; [hello] | find ell | to json | table")]
#[nu_test_support::test]
fn does_not_highlight(#[case] code: &str) -> Result {
    let shown: String = test().run(code)?;
    assert!(!shown.contains("\x1b"), "{shown:?}");
    Ok(())
}

#[test]
fn keeps_tabs() -> Result {
    let shown = run_with_colors(r#""a\tb" | find a | table"#)?;
    assert!(shown.contains("\tb"), "{shown:?}");
    Ok(())
}

/// The values a closure returns were never searched.
#[rstest]
#[case::each("[foo] | find foo | each { 'food court' }")]
#[case::each_single_value("'foo' | find foo | each { 'food court' }")]
#[case::each_echo("'foo' | find foo | each { $in + 'd' }")]
#[case::par_each("[foo] | find foo | par-each { 'food court' }")]
#[case::par_each_single_value("'foo' | find foo | par-each { 'food court' }")]
#[nu_test_support::test]
fn new_values_are_not_highlighted(#[case] code: &str) -> Result {
    let shown = run_with_colors(&format!("{code} | table"))?;
    assert!(!shown.contains(ON), "{shown:?}");
    Ok(())
}

/// An invalid regex can only come from the user. It must not keep the data from being shown.
#[test]
fn ignores_invalid_metadata() -> Result {
    let shown = run_with_colors(
        "[hello] | metadata set {|| merge {search_highlight: {regex: '('}} } | table",
    )?;
    assert!(shown.contains("hello"), "{shown:?}");
    Ok(())
}
