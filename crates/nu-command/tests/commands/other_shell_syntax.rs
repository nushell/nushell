use nu_test_support::prelude::*;
use rstest::rstest;

const WARNING: &str = "nu::parser::other_shell_syntax";

/// The warnings for code that is parsed but doesn't run
fn warnings(code: &str) -> Result<String> {
    let code =
        format!("extern known [--prefix: string, ...args]; alias e = ^echo; if false {{ {code} }}");
    let result: CompleteResult = test().run_with_data(
        "let code; with-env {lower_env: x} { nu -n --no-std-lib -c $code | complete }",
        code,
    )?;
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
#[case::variable("^make prefix=$HOME/x", "prefix=($env.HOME)/x")]
#[case::variable_in_braces("^make -a${HOME}/x", "-a($env.HOME)/x")]
#[case::nu_variable("let a = 1; ^echo --a=$a", "--a=($a)")]
#[case::two_variables("^echo a$HOME/b$USER", "a($env.HOME)/b($env.USER)")]
// Known externals pass even declared flags verbatim.
#[case::declared_flag("let a = 'x'; known --prefix=$a", "--prefix=($a)")]
#[case::undeclared_flag("let a = 1; known --other=$a", "--other=($a)")]
#[case::env_variable("^echo --a=$env.HOME/x", "--a=($env.HOME)/x")]
#[case::lowercase_env_variable("^echo --a=$lower_env", "--a=($env.lower_env)")]
#[case::shadows_env_variable("let lower_env = 1; ^echo --a=$lower_env", "--a=($lower_env)")]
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
#[case::quoted_variable("^echo 'a$HOME' \"a$HOME\" a'$HOME'")]
#[case::interpolated_variable("^echo $\"a($env.HOME)\" a($env.HOME)")]
#[case::spread("let a = [1]; ^echo ...$a")]
#[case::dollar_sign("^echo a$ a$1 a$|b")]
#[nu_test_support::test]
#[deps(NU)]
fn does_not_warn_about_other_text(#[case] code: &str) -> Result {
    assert_eq!(warnings(code)?, "");
    Ok(())
}

#[rstest]
#[case::empty_braces("{}")]
#[case::template("{{.Names}}")]
#[case::awk("{print}")]
#[nu_test_support::test]
#[deps(TESTBIN_COCOCO)]
fn braces_as_argument(#[case] text: &str) -> Result {
    match test().run(format!("cococo {text}")).expect_shell_error()? {
        ShellError::CantConvert { help, .. } => {
            assert_contains(format!("`'{text}'`"), help.unwrap_or_default());
        }
        err => return Err(err.into()),
    }
    test().run(format!("cococo '{text}'")).expect_value_eq(text)
}
