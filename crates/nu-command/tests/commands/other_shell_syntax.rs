use nu_test_support::prelude::*;
use rstest::rstest;

const WARNING: &str = "nu::parser::other_shell_syntax";

/// The warnings for code that is parsed but doesn't run
fn warnings(code: &str) -> Result<String> {
    let code = format!("extern known [...args]; alias e = ^echo; if false {{ {code} }}");
    let result: CompleteResult =
        test().run_with_data("let code; nu -n --no-std-lib -c $code | complete", code)?;
    assert_eq!(result.exit_code, 0, "{}", result.stderr);
    Ok(result.stderr)
}

#[rstest]
#[case::out("^echo x > file", "o> file")]
#[case::no_space("^echo x >file", "o> file")]
#[case::append("^echo x >> file", "o>> file")]
#[case::fd("^echo x 1> file", "o> file")]
#[case::err("^echo x 2>/dev/null", "e> /dev/null")]
#[case::out_and_err("^echo x &> file", "o+e> file")]
#[case::to_stderr("^echo x >&2", "print --stderr")]
#[case::input("^cat < file", "open --raw file")]
#[case::background("^echo x &", "job spawn")]
#[case::known_external("known x > file", "o> file")]
#[case::alias("e x > file", "o> file")]
#[nu_test_support::test]
#[deps(NU)]
fn warns_about_syntax_of_other_shells(#[case] code: &str, #[case] hint: &str) -> Result {
    let warnings = warnings(code)?;
    assert_contains(WARNING, &warnings);
    assert_contains(hint, &warnings);
    Ok(())
}

#[rstest]
#[case::quoted("^echo x '>' file")]
#[case::redirection("^echo x o> file e> other")]
#[case::part_of_a_word("^echo a>b a&b -> <name>")]
#[case::version("^echo >=1.0")]
#[case::without_a_file("^echo >")]
#[case::ampersand_between_arguments("^echo a & b")]
#[case::comparison("1 > 2")]
#[nu_test_support::test]
#[deps(NU)]
fn does_not_warn_about_other_text(#[case] code: &str) -> Result {
    assert_eq!(warnings(code)?, "");
    Ok(())
}
