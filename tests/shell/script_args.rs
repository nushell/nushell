use nu_test_support::playground::Playground;
use nu_test_support::prelude::*;
use rstest::rstest;

const MAIN: &str = "
    def main [
        --list(-l): list<string>
        --record: record
        --either: oneof<string, list<int>>
        --string: string
        --untyped: any
        --closures: list<closure>
        --nested: oneof<string, record>
        table?: table
        ...rest: list<int>
    ] {
        {
            list: $list, record: $record, either: $either, string: $string
            untyped: $untyped, table: $table, rest: $rest
        }
        | items {|name, value| if ($value | is-not-empty) { {$name: $value} } }
        | compact
        | reduce --fold {} {|it, all| $all | merge $it }
        | to nuon --raw
    }
";

/// What `main` gets for `args`
fn run(playground: &Playground, args: &str, inline: bool) -> Result<CompleteResult> {
    playground.file("test.nu", MAIN)?;
    let script = if inline {
        "-c (open --raw test.nu)"
    } else {
        "test.nu"
    };
    test()
        .cwd(playground.path())
        .run(format!("nu -n {script} {args} | complete"))
}

#[rstest]
#[case::list("--list '[a, b]'", "{list:[a,b]}")]
#[case::separated_by_space("--list '[a b]'", "{list:[a,b]}")]
#[case::short_flag("-l '[a b]'", "{list:[a,b]}")]
#[case::equals("'--list=[a b]'", "{list:[a,b]}")]
#[case::text_is_kept("--list '[1.10 01]'", "{list:[\"1.10\",\"01\"]}")]
#[case::record("--record '{a: 1, b: [x]}'", "{record:{a:1,b:[x]}}")]
#[case::json("--record '{\"a\": {\"b\": null}}'", "{record:{a:{b:null}}}")]
#[case::oneof("--either '[1 2]'", "{either:[1,2]}")]
#[case::positionals("'[[a]; [1]]' '[1 2]' '[3]'", "{table:[[a];[1]],rest:[[1,2],[3]]}")]
#[case::several(
    "--list '[a b]' --string '[a b]' --record '{a: 1}'",
    "{list:[a,b],record:{a:1},string:\"[a b]\"}"
)]
#[case::string("--string '[a, b]'", "{string:\"[a, b]\"}")]
#[case::untyped("--untyped '[a, b]'", "{untyped:\"[a, b]\"}")]
#[nu_test_support::test]
#[deps(NU)]
fn passes_data_to_scripts(
    #[case] args: &str,
    #[case] expected: &str,
    #[values(false, true)] inline: bool,
    #[ignore] playground: Playground,
) -> Result {
    let result = run(&playground, args, inline)?;
    assert_eq!(result.stdout.trim(), expected, "{}", result.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn list_is_text_if_only_a_record_fits(playground: Playground) -> Result {
    let result = run(&playground, "--nested '[\"$(print INJECTED)\"]'", false)?;
    assert_eq!(result.stdout.trim(), "{}", "{}", result.stderr);
    Ok(())
}

#[rstest]
#[case::subexpression("--list '[(print INJECTED)]'")]
#[case::variable("--list '[$nu.pid]'")]
#[case::spread("--list '[...(print INJECTED)]'")]
#[case::interpolation("--list '[$\"(print INJECTED)\"]'")]
#[case::after_the_list("--list '[a]; print INJECTED #]'")]
#[case::pipe("--list '[a] | print INJECTED #]'")]
#[case::next_line("--list \"[a]\\nprint INJECTED #]\"")]
#[case::comment("--list '[a] #]'")]
#[case::closure("--record '{a: {|| print INJECTED}}'")]
#[case::record_as_closure("--closures '[{print: INJECTED}]'")]
#[case::unclosed("--list '[a'")]
// A list where a string is expected is a bare word, which can have code in it.
#[case::list_as_string("--list '[[\"$(print INJECTED)\"]]'")]
#[case::record_as_string("--list '[{a: \"(print INJECTED)\"}]'")]
#[nu_test_support::test]
#[deps(NU)]
fn does_not_run_code(#[case] args: &str, #[ignore] playground: Playground) -> Result {
    let result = run(&playground, args, false)?;
    assert_contains_not("INJECTED", &result.stdout);
    assert_contains("_mismatch", &result.stderr);
    assert_eq!(result.exit_code, 1);
    Ok(())
}

/// Text that a `oneof` takes as a glob or a path stays in quotes, so that it isn't expanded.
#[rstest]
#[case::glob("oneof<glob, list<glob>>", "[ab]*.txt")]
#[case::path("oneof<path, list<path>>", "[a]/.../b")]
#[nu_test_support::test]
#[deps(NU)]
fn text_for_another_type_is_kept(#[case] shape: &str, #[case] text: &str) -> Result {
    test()
        .run(format!(
            "nu -n -c 'def main [x: {shape}] {{ $x | into string }}' '{text}' | str trim"
        ))
        .expect_value_eq(text)
}
