use std::path::Path;

use nu_protocol::shell_error;
use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
fn parses_file_with_uppercase_extension(playground: Playground) -> Result {
    playground.file(
        "nu.zion.JSON",
        indoc::indoc! {r#"
        {
            "glossary": {
                "GlossDiv": {
                    "GlossList": {
                        "GlossEntry": {
                            "ID": "SGML"
                        }
                    }
                }
            }
        }
    "#},
    )?;

    let code = "
        open nu.zion.JSON
        | get glossary.GlossDiv.GlossList.GlossEntry.ID
    ";

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("SGML")
}

#[test]
fn filename_converter_precedes_extensions(playground: Playground) -> Result {
    playground.file("fstab", "first")?;
    playground.file("service.conf", "second")?;
    playground.file("other.filename service.conf", "THIRD")?;
    let code = r#"
        def "from filename fstab" [] { str uppercase }
        def "from filename service.conf" [] { str uppercase }
        def "from conf" [] { str lowercase }
        [(open fstab) (open service.conf) (open 'other.filename service.conf') (open -r service.conf)]
    "#;
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["FIRST", "SECOND", "third", "second"])
}

#[test]
fn parses_file_with_tar_gz_extension(playground: Playground) -> Result {
    playground.file("file.tar.gz", "this is a tar.gz file")?;

    let code = r#"
        hide "from tar.gz" ;
        hide "from gz" ;
        
        def "from tar.gz" [] { 'opened tar.gz' } ;
        def "from gz" [] { 'opened gz' } ;
        open file.tar.gz
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("opened tar.gz")
}

#[test]
fn parses_file_with_tar_xz_extension(playground: Playground) -> Result {
    playground.file("file.tar.xz", "this is a tar.xz file")?;

    let code = r#"
        hide "from tar.xz" ;
        hide "from xz" ;
        hide "from tar" ;
        
        def "from tar" [] { 'opened tar' } ;
        def "from xz" [] { 'opened xz' } ;
        open file.tar.xz
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("opened xz")
}

#[test]
fn parses_dotfile(playground: Playground) -> Result {
    playground.file(".gitignore", "/target/")?;

    let code = r#"
        hide "from gitignore" ;
        
        def "from gitignore" [] { 'opened gitignore' } ;
        open .gitignore
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("opened gitignore")
}

#[test]
fn parses_csv(playground: Playground) -> Result {
    playground.file(
        "nu.zion.csv",
        indoc::indoc! {"
        author,lang,source
        JT Turner,Rust,New Zealand
        Andres N. Robalino,Rust,Ecuador
        Yehuda Katz,Rust,Estados Unidos
    "},
    )?;

    let code = r#"
        open nu.zion.csv
        | where author == "Andres N. Robalino"
        | get source.0
    "#;

    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq("Ecuador")
}

/// A `from <ext>` alias is rejected with an error suggesting a `def`, instead of failing with
/// "Can't run alias directly" (#18725).
#[test]
fn open_with_a_from_alias_suggests_def(playground: Playground) -> Result {
    playground.file("deno.jsonc", r#"{"name": "nu"}"#)?;
    playground.file("plain.foo", "a,b\n1,2\n")?;

    let code = r#"alias "from jsonc" = from json; open deno.jsonc"#;
    let err = test().cwd(playground.path()).run(code).expect_error()?;
    assert_contains("Can't open file with alias `from jsonc`", err.to_string());
    assert_contains("def 'from jsonc' [] { from json }", format!("{err:?}"));
    assert!(!format!("{err:?}").contains("Can't run alias directly"));

    // The suggestion keeps the alias's flags.
    let code = r#"alias "from foo" = from csv --noheaders; open plain.foo"#;
    let err = test().cwd(playground.path()).run(code).expect_error()?;
    assert_contains(
        "def 'from foo' [] { from csv --noheaders }",
        format!("{err:?}"),
    );

    Ok(())
}

/// An alias over the converter it shadows (`alias "from json" = from json --objects`) can't
/// become a `def` of that name, which would call itself, so the help shows the explicit pipeline.
#[test]
fn open_with_a_shadowing_from_alias_suggests_a_pipeline(playground: Playground) -> Result {
    playground.file("data.json", r#"{"name": "nu"}"#)?;

    let code = r#"alias "from json" = from json --objects; open data.json"#;
    let err = test().cwd(playground.path()).run(code).expect_error()?;
    assert_contains("Can't open file with alias `from json`", err.to_string());
    assert_contains(
        "open --raw data.json | from json --objects",
        format!("{err:?}"),
    );
    assert!(!format!("{err:?}").contains("def 'from json'"));

    Ok(())
}

// sample.db has the following format:
//
// ╭─────────┬────────────────╮
// │ strings │ [table 6 rows] │
// │ ints    │ [table 5 rows] │
// │ floats  │ [table 4 rows] │
// ╰─────────┴────────────────╯
//
// In this case, this represents a sqlite database
// with three tables named `strings`, `ints`, and `floats`.
//
// Each table has different columns. `strings` has `x` and `y`, while
// `ints` has just `z`, and `floats` has only the column `f`. In general, when working
// with sqlite, one will want to select a single table, e.g.:
//
// open sample.db | get ints
// ╭───┬──────╮
// │ # │  z   │
// ├───┼──────┤
// │ 0 │    1 │
// │ 1 │   42 │
// │ 2 │  425 │
// │ 3 │ 4253 │
// │ 4 │      │
// ╰───┴──────╯

#[cfg(feature = "sqlite")]
#[rstest]
#[case::columns("columns | length", 3)]
fn sqlite_database_operations(#[case] operation: &str, #[case] expected: impl IntoValue) -> Result {
    let mut tester = test().cwd("tests/fixtures/formats");
    let sample: Value = tester.run("open sample.db")?;
    tester
        .run_with_data(operation, sample)
        .expect_value_eq(expected)
}

#[cfg(feature = "sqlite")]
#[rstest]
#[case::columns("columns | first", "z")]
#[case::values("values | first | first", 1)]
#[case::generic_filter("take 2 | update z {|row| $row.z + 1 } | get z.0", 2)]
#[case::sort("sort | first | get z", 1)]
#[case::headers("headers | columns | first", "1")]
#[case::drop_column("drop column | first | columns | length", 0)]
#[case::roll_up("roll up | first | get z", 42)]
#[case::roll_down("roll down | first | get z", ())]
#[case::chunks("chunks 2 | length", 3)]
#[case::window("window 2 | length", 4)]
#[case::reverse("reverse | last | get z", 1)]
#[case::reject("reject z | first | columns | length", 0)]
#[case::drop_nth("drop nth 1 | get z.1", 425)]
#[case::compact("compact z | length", 4)]
#[case::rename("rename n | columns | first", "n")]
#[case::transpose("transpose | columns | first", "column0")]
#[case::zip("zip [1 2 3 4 5] | length", 5)]
#[case::enumerate("enumerate | first | get index", 0)]
#[case::flatten("flatten | first | get z", 1)]
#[case::append("append {z: 99} | last | get z", 99)]
#[case::prepend("prepend {z: 0} | first | get z", 0)]
#[case::reduce("reduce -f 0 {|row, acc| $acc + ($row.z | default 0) }", 4721)]
#[case::each("each {|row| $row.z } | length", 4)]
#[case::par_each("par-each {|row| $row.z } | length", 4)]
#[case::upsert("upsert z 0 | last | get z", 0)]
#[case::default("default 0 z | last | get z", 0)]
#[case::update_cells("update cells {default (-1) | $in + 1 } | last | get z", 0)]
#[case::every("every 2 | length", 3)]
#[case::first("first 2 | get z.1", 42)]
#[case::last("last 2 | get z.0", 4253)]
#[case::take("take 3 | length", 3)]
#[case::skip("skip 2 | get z.0", 425)]
#[case::slice("slice 1..3 | get z.1", 425)]
#[case::select("select z | columns | first", "z")]
#[case::where_("where z > 100 | length", 2)]
#[case::sort_by("sort-by z | get z.1", 42)]
#[case::uniq("uniq | length", 5)]
#[case::uniq_by("uniq-by z | length", 5)]
#[case::is_empty("is-empty", false)]
#[case::is_not_empty("is-not-empty", true)]
#[case::all("all {|row| $row.z != null }", false)]
#[case::any("any {|row| $row.z == null }", true)]
#[case::take_while("take while {|row| $row.z < 1000 } | length", 3)]
#[case::skip_while("skip while {|row| $row.z < 1000 } | first | get z", 4253)]
#[case::take_until("take until {|row| $row.z > 1000 } | length", 3)]
#[case::skip_until("skip until {|row| $row.z > 1000 } | first | get z", 4253)]
#[case::insert("insert n 1 | first | get n", 1)]
#[case::update("update z 0 | first | get z", 0)]
#[case::wrap("wrap wrapped | columns | first", "wrapped")]
#[case::interleave("interleave { [{z: 999}] } | length", 6)]
#[case::rotate("rotate --ccw | columns | first", "column0")]
#[case::group_by(
    "group-by z",
    test_value!({
        "1": [{z: 1}],
        "42": [{z: 42}],
        "425": [{z: 425}],
        "4253": [{z: 4253}],
    })
)]
#[case::get("get z.0", 1)]
#[case::length("length", 5)]
#[case::merge("first | merge {n: 1} | get n", 1)]
#[case::merge_deep("first | merge deep {n: {x: 1}} | get n.x", 1)]
#[case::items("first | items {|k, v| $k } | length", 1)]
#[case::chunk_by("chunk-by {|row| (($row.z | default 0) mod 2) } | length", 4)]
#[case::drop("drop 1 | length", 4)]
#[case::shuffle("shuffle | length", 5)]
#[case::split_list("split list 2 | flatten | length", 5)]
#[case::each_while("each while {|row| $row } | length", 5)]
// note: `tee`'s closure does not bind positional params for stream inputs, which used to
// surface a `variable not found` error row that `length` swallowed and counted (6 = 5 rows
// + 1 masked error). Since `length` now propagates stream errors, drop the row with a
// closure that takes no arguments (`tee { ignore }`), keeping streaming intact.
#[case::tee("tee { ignore } | flatten | length", 5)]
#[case::where_closure("where {|row| $row.z > 100 } | length", 2)]
fn sqlite_int_table_operations(
    #[case] operation: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let mut tester = test().cwd("tests/fixtures/formats");
    let sample: Value = tester.run("open sample.db | get ints")?;
    tester
        .run_with_data(operation, sample)
        .expect_value_eq(expected)
}

#[cfg(feature = "sqlite")]
#[rstest]
#[case::get_column("get x.0", "hello")]
#[case::move_("move x --after y | columns | first", "y")]
#[case::find("find --no-highlight hello | get x.1", "hello")]
#[case::roll_left("roll left | columns | first", "y")]
#[case::roll_right("roll right | columns | first", "y")]
#[case::join("join [[x tag]; [hello a] [nushell b]] x | length", 4)]
fn sqlite_string_table_operations(
    #[case] operation: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let mut tester = test().cwd("tests/fixtures/formats");
    let sample: Value = tester.run("open sample.db | get strings")?;
    tester
        .run_with_data(operation, sample)
        .expect_value_eq(expected)
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_get_table_lines_errors_with_type_mismatch() -> Result {
    let mut tester = test().cwd("tests/fixtures/formats");
    let sample: Value = tester.run("open sample.db | get ints")?;
    tester
        .run_with_data("lines", sample)
        .expect_error_code_eq("nu::shell::only_supports_this_input_type")
}

#[test]
fn parses_toml() -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run("open cargo_sample.toml | get package.edition")
        .expect_value_eq("2018")
}

#[test]
fn parses_tsv() -> Result {
    let code = "
        open caco3_plastics.tsv
        | first
        | get origin
    ";

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("SPAIN")
}

#[test]
fn parses_json() -> Result {
    let code = "
        open sgml_description.json
        | get glossary.GlossDiv.GlossList.GlossEntry.GlossSee
    ";

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("markup")
}

#[test]
fn parses_xml() -> Result {
    let code = "
        open jt.xml
        | get content
        | where tag == channel
        | get content
        | flatten
        | where tag == item
        | get content
        | flatten
        | where tag == guid
        | get content.0.content.0
    ";

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("https://www.jntrnr.com/off-to-new-adventures/")
}

#[test]
fn error_if_file_not_found() -> Result {
    let dir = Path::new("tests/fixtures/formats");

    let err = test()
        .cwd(dir)
        .run("open i_dont_exist.txt")
        .expect_io_error()?;

    assert_eq!(err.kind, shell_error::io::ErrorKind::FileNotFound);
    assert!(
        err.path
            .expect("error should include path")
            .ends_with(dir.join("i_dont_exist.txt"))
    );
    Ok(())
}

#[rstest]
#[case::pattern("open nope*.json")]
#[case::brackets_in_the_name("open 'nope[1].json'")]
#[case::variable("let file = 'nope[1].json'; open $file")]
#[case::raw("open --raw nope*.json")]
#[case::after_a_file("open sample.url nope*.json")]
#[case::after_a_database("open sample.db nope*.json")]
#[nu_test_support::test]
fn error_if_nothing_matches(#[case] code: &str) -> Result {
    let err = test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_io_error()?;
    assert_eq!(err.kind, shell_error::io::ErrorKind::FileNotFound);
    Ok(())
}

#[test]
fn open_wildcard() -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run("open *.nu | where $it =~ echo | length")
        .expect_value_eq(3)
}

#[test]
fn open_multiple_files() -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run("open caco3_plastics.csv caco3_plastics.tsv | get tariff_item | into int | math sum")
        .expect_value_eq(58309279992i64)
}

/// Files without a converter are chained into one byte stream instead of 8 KiB chunks (#10027).
#[test]
fn open_multiple_files_chains_byte_streams(playground: Playground) -> Result {
    playground.file("first.txt", "a".repeat(10000))?;
    playground.file("second.txt", "b".repeat(20000))?;
    let lines = (1..=2000)
        .map(|i| format!("line {i}\n"))
        .collect::<String>();
    playground.file("lines.txt", lines)?;

    for open in [
        "open --raw first.txt second.txt",
        "open first.txt second.txt",
    ] {
        test()
            .cwd(playground.path())
            .run(format!("{open} | str length"))
            .expect_value_eq(30000)?;
    }

    test()
        .cwd(playground.path())
        .run("open lines.txt lines.txt | lines | length")
        .expect_value_eq(4000)?;

    test()
        .cwd(playground.path())
        .run(r#"open lines.txt lines.txt | lines | where $it !~ '^line \d+$' | length"#)
        .expect_value_eq(0)
}

/// A typed byte stream from a `from` converter keeps its type when the files are chained.
#[test]
fn open_multiple_files_keeps_converter_stream_type(playground: Playground) -> Result {
    playground.file("h1.foo", "hello")?;
    playground.file("h2.foo", "world")?;

    test()
        .cwd(playground.path())
        .run(r#"def "from foo" [] { into binary }; open h1.foo h2.foo | collect | to nuon"#)
        .expect_value_eq("0x[68656C6C6F776F726C64]")
}

#[test]
fn test_open_block_command() -> Result {
    let code = r#"
        def "from blockcommandparser" [] { lines | split column ",|," }
        open sample.blockcommandparser
    "#;

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(test_table![
            ["column0", "column1"];
            ["a", "b"],
            ["c", "d"],
        ])
}

#[test]
fn test_open_with_converter_flags() -> Result {
    // https://github.com/nushell/nushell/issues/13722
    let code = r#"
        def "from blockcommandparser" [ --flag ] { if $flag { "yes" } else { "no" } }
        open sample.blockcommandparser
    "#;

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq("no")
}

#[test]
fn open_takes_names_from_find(playground: Playground) -> Result {
    playground.empty_file("nu.zion.txt")?;
    let code = "ls | find nu.zion | get 0 | get name | open $in";
    let _: Value = test().cwd(playground.path()).run(code)?;
    Ok(())
}

#[test]
fn open_follow_waits_for_new_lines(playground: Playground) -> Result {
    let code = r#"
        "a\nb\n" | save app.log
        job spawn { sleep 300ms; "c\n" | save --append app.log }
        open --follow app.log | lines | first 3
    "#;
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["a", "b", "c"])
}

#[test]
fn open_follow_does_not_parse_the_file(playground: Playground) -> Result {
    let code = r#""[1]\n[2]\n" | save log.json; open --follow log.json | lines | first 2"#;
    test()
        .cwd(playground.path())
        .run(code)
        .expect_value_eq(["[1]", "[2]"])
}

#[test]
fn open_follow_takes_one_file(playground: Playground) -> Result {
    playground.empty_file("a.log")?;
    playground.empty_file("b.log")?;
    let error = test()
        .cwd(playground.path())
        .run("open --follow *.log")
        .expect_shell_error()?;
    assert_contains("Can only follow one file", error.to_string());
    Ok(())
}

#[test]
fn open_no_parameter() -> Result {
    let err = test().run("open").expect_shell_error()?;
    assert_contains("needs filename", err.to_string());
    Ok(())
}

#[track_caller]
#[rstest]
#[case("a]c")]
#[case("a[c")]
#[case("a[bc]d")]
#[case("a][c")]
fn open_literal_file_with_glob_metachars(
    #[ignore] playground: Playground,
    #[case] src_name: &str,
) -> Result {
    playground.file(src_name, "hello")?;
    let src = playground.path().join(src_name);
    test()
        .cwd(playground.path())
        .run(format!("open '{}'", src.display()))
        .expect_value_eq("hello")
}

#[track_caller]
#[rstest]
#[case("a]c")]
#[case("a[c")]
#[case("a[bc]d")]
#[case("a][c")]
fn open_variable_file_with_glob_metachars(
    #[ignore] playground: Playground,
    #[case] src_name: &str,
) -> Result {
    playground.file(src_name, "hello")?;
    let src = playground.path().join(src_name);
    test()
        .cwd(playground.path())
        .run(format!("let f = '{}'; open $f", src.display()))
        .expect_value_eq("hello")
}

#[cfg(not(windows))]
#[rstest]
#[case("a]?c")]
#[case("a*.?c")]
// windows doesn't allow filename with `*`.
fn open_literal_files_with_glob_metachars_nw(
    #[ignore] playground: Playground,
    #[case] src_name: &str,
) -> Result {
    open_literal_file_with_glob_metachars(playground, src_name)
}

#[cfg(not(windows))]
#[rstest]
#[case("a]?c")]
#[case("a*.?c")]
// windows doesn't allow filename with `*`.
fn open_variable_files_with_glob_metachars_nw(
    #[ignore] playground: Playground,
    #[case] src_name: &str,
) -> Result {
    open_variable_file_with_glob_metachars(playground, src_name)
}

#[test]
fn open_files_inside_glob_metachars_dir(playground: Playground) -> Result {
    let sub_dir = "test[]";
    playground.file("test[]/test_file.txt", "hello")?;

    test()
        .cwd(playground.path().join(sub_dir))
        .run("open test_file.txt")
        .expect_value_eq("hello")
}

fn assert_open_quoted_symlink_in_bracket_path(playground: Playground) -> Result {
    playground.file("work[1]/marker.txt", "inside")?;
    playground.file("outer.txt", "outside")?;
    playground.file("work[1]/a/outer.txt", "lexical parent")?;
    playground.symlink("work[1]", "work[1]/a/up")?;
    let mut tester = test().cwd(playground.path());

    tester
        .run("open --raw 'work[1]/a/up/marker.txt'")
        .expect_value_eq("inside")?;
    // Compare with the platform's own resolution of `..` through a directory link.
    let expected = std::fs::read_to_string(playground.path().join("work[1]/a/up/../outer.txt"))?;
    tester
        .run("open --raw 'work[1]/a/up/../outer.txt'")
        .expect_value_eq(expected)
}

#[test]
#[exp(nu_experimental::DC_GLOB = false)]
fn open_quoted_symlink_in_bracket_path(playground: Playground) -> Result {
    assert_open_quoted_symlink_in_bracket_path(playground)
}

#[test]
#[exp(nu_experimental::DC_GLOB)]
fn open_dc_glob_quoted_symlink_in_bracket_path(playground: Playground) -> Result {
    assert_open_quoted_symlink_in_bracket_path(playground)
}

#[cfg(unix)]
fn assert_open_quoted_path_reports_permission_denied(playground: Playground) -> Result {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    if nix::unistd::Uid::effective().is_root() {
        return Ok(());
    }

    playground.file("private/[1]", "contents")?;
    let directory = playground.path().join("private");
    let permissions = fs::metadata(&directory)?.permissions();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o000))?;
    let result = test()
        .cwd(playground.path())
        .run("open --raw 'private/[1]'")
        .expect_io_error();
    fs::set_permissions(&directory, permissions)?;

    pretty_assertions::assert_matches!(
        result?.kind,
        shell_error::io::ErrorKind::Std(std::io::ErrorKind::PermissionDenied, ..)
    );
    Ok(())
}

#[cfg(unix)]
#[test]
#[exp(nu_experimental::DC_GLOB = false)]
fn open_quoted_path_reports_permission_denied(playground: Playground) -> Result {
    assert_open_quoted_path_reports_permission_denied(playground)
}

#[cfg(unix)]
#[test]
#[exp(nu_experimental::DC_GLOB)]
fn open_dc_glob_quoted_path_reports_permission_denied(playground: Playground) -> Result {
    assert_open_quoted_path_reports_permission_denied(playground)
}

#[rstest]
#[case::csv("random_numbers.csv", "text/csv")]
#[case::tsv("caco3_plastics.tsv", "text/tab-separated-values")]
#[case::json("sample-simple.json", "application/json")]
#[case::ini("sample.ini", "text/plain")]
#[case::xlsx("sample_data.xlsx", "vnd.openxmlformats-officedocument")]
#[case::nu("sample_def.nu", "application/x-nuscript")]
#[case::eml("sample.eml", "message/rfc822")]
#[case::toml("cargo_sample.toml", "text/x-toml")]
#[case::yaml("appveyor.yml", "application/yaml")]
fn test_content_types_with_open_raw(#[case] file: &str, #[case] content_type: &str) -> Result {
    let actual: String = test()
        .cwd("tests/fixtures/formats")
        .run(format!("open --raw {file} | metadata | get content_type"))?;

    assert_contains(content_type, actual);
    Ok(())
}

#[rstest]
#[case::csv("random_numbers.csv")]
#[case::tsv("caco3_plastics.tsv")]
#[case::json("sample-simple.json")]
#[case::xlsx("sample_data.xlsx")]
#[case::toml("cargo_sample.toml")]
#[case::yaml("appveyor.yml")]
fn test_metadata_without_raw_has_no_content_type(#[case] file: &str) -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run(format!(
            "(open {file} | metadata | get content_type?) == null"
        ))
        .expect_value_eq(true)
}

#[rstest]
#[case::csv("random_numbers.csv")]
#[case::tsv("caco3_plastics.tsv")]
#[case::json("sample-simple.json")]
#[case::xlsx("sample_data.xlsx")]
#[case::toml("cargo_sample.toml")]
#[case::yaml("appveyor.yml")]
fn test_metadata_without_raw_has_source(#[case] file: &str) -> Result {
    let source: String = test()
        .cwd("tests/fixtures/formats")
        .run(format!("open {file} | metadata | get source?"))?;
    assert_contains(file, source);
    Ok(())
}

#[rstest]
#[case::nu("sample_def.nu", "application/x-nuscript")]
// Only when not using nu_plugin_formats
#[case::ini("sample.ini", "text/plain")]
#[case::eml("sample.eml", "message/rfc822")]
fn test_metadata_without_raw_has_content_type(
    #[case] file: &str,
    #[case] content_type: &str,
) -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run(format!("open {file} | metadata | get content_type?"))
        .expect_value_eq(content_type)
}

#[rstest]
#[case::nu("sample_def.nu", "sample_def")]
// Only when not using nu_plugin_formats
#[case::ini("sample.ini", "sample.ini")]
#[case::eml("sample.eml", "sample.eml")]
fn test_metadata_without_raw_has_source_for_files_with_content_type(
    #[case] file: &str,
    #[case] source_contains: &str,
) -> Result {
    let source: String = test()
        .cwd("tests/fixtures/formats")
        .run(format!("open {file} | metadata | get source?"))?;
    assert_contains(source_contains, source);
    Ok(())
}

#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "os"))]
#[test]
fn open_preserves_all_bytes_from_fd_pipe(playground: Playground) -> Result {
    use std::io::Write;
    use std::os::fd::AsRawFd;

    let fd_path = |fd: std::os::fd::RawFd| {
        if cfg!(target_os = "linux") {
            format!("/proc/self/fd/{fd}")
        } else {
            format!("/dev/fd/{fd}")
        }
    };

    for payload in ["0123456789abcdefHELLO", "short"] {
        let (reader, mut writer) = os_pipe::pipe()?;
        writer.write_all(payload.as_bytes())?;
        drop(writer);

        let path = fd_path(reader.as_raw_fd());
        test()
            .run(format!("open '{path}'"))
            .expect_value_eq(payload)?;
        drop(reader);
    }

    // A pipe starting with SQLite's 16-byte magic header must stream intact,
    // not be treated as a SQLite database or lose its leading bytes.
    {
        let payload = b"SQLite format 3\0rest";
        let (reader, mut writer) = os_pipe::pipe()?;
        writer.write_all(payload)?;
        drop(writer);

        let path = fd_path(reader.as_raw_fd());
        test()
            .run(format!("open '{path}' | into binary"))
            .expect_value_eq(Value::test_binary(payload.to_vec()))?;
        drop(reader);
    }

    // A `.json` symlink pointing to an fd pipe must pass all bytes from offset 0
    // into `from json` without losing the leading `{...}`.
    {
        let (reader, mut writer) = os_pipe::pipe()?;
        writer.write_all(br#"{"first_key":"0123456789abcdef","ok":true}"#)?;
        drop(writer);

        let link_path = playground.path().join("pipe.json");
        std::os::unix::fs::symlink(fd_path(reader.as_raw_fd()), &link_path)?;

        test()
            .cwd(playground.path())
            .run("open pipe.json")
            .expect_value_eq(test_value!({
                first_key: "0123456789abcdef",
                ok: true,
            }))?;
        drop(reader);
    }

    Ok(())
}

#[cfg(unix)]
#[test]
fn open_preserves_all_bytes_from_named_fifo(playground: Playground) -> Result {
    use std::io::Write;
    use std::process::Command;

    let fifo_path = playground.path().join("pipe.txt");
    let status = Command::new("mkfifo").arg(&fifo_path).status()?;
    assert!(status.success(), "mkfifo failed with status: {status}");

    // Open O_RDWR so opening and writing never block without a separate writer thread.
    let mut rw = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo_path)?;
    rw.write_all(b"0123456789abcdefHELLO")?;

    // `open` returns a lazy `ByteStream`; drop `rw` before draining so EOF arrives
    // after the buffered bytes without deadlocking.
    let pipeline = test().cwd(playground.path()).run_raw("open pipe.txt")?;
    drop(rw);

    assert_eq!(
        pipeline.body.into_value(nu_protocol::Span::test_data())?,
        Value::test_string("0123456789abcdefHELLO")
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn open_reads_a_dotenv_named_fifo_once(playground: Playground) -> Result {
    use std::process::Command;

    let open = |contents: &'static [u8]| -> Result<Value> {
        let fifo_path = playground.path().join(".env");
        let status = Command::new("mkfifo").arg(&fifo_path).status()?;
        assert!(status.success(), "mkfifo failed with status: {status}");

        // Opening a FIFO blocks until the other end is open too, so write from another thread.
        let path = fifo_path.clone();
        let writer = std::thread::spawn(move || std::fs::write(path, contents));
        let value = test().cwd(playground.path()).run("open .env")?;
        writer.join().expect("the writer should not panic")?;
        std::fs::remove_file(fifo_path)?;
        Ok(value)
    };

    assert_eq!(open(b"A=1\n")?, test_value!({ A: "1" }));
    // Not text, so it opens as raw data.
    assert_eq!(open(b"\xff\x00")?, Value::test_binary(b"\xff\x00"));
    Ok(())
}

#[cfg(all(unix, feature = "sqlite"))]
#[test]
fn open_follows_sqlite_symlink(playground: Playground) -> Result {
    let link_path = playground.path().join("linked.db");
    std::os::unix::fs::symlink(FIXTURES.join("formats/sample.db"), &link_path)?;
    test()
        .cwd(playground.path())
        .run("open linked.db | describe")
        .expect_value_eq("SQLiteDatabase")
}

#[cfg(feature = "sqlite")]
#[rstest]
#[case::two_sqlite_files("open sample.db sample.db | length", 2)]
#[case::two_sqlite_files_first_columns("open sample.db sample.db | get 0 | columns | length", 3)]
#[case::sqlite_then_toml("open sample.db cargo_sample.toml | length", 2)]
#[case::toml_then_sqlite("open cargo_sample.toml sample.db | length", 2)]
fn open_multiple_paths_including_sqlite(#[case] command: &str, #[case] expected: i64) -> Result {
    test()
        .cwd("tests/fixtures/formats")
        .run(command)
        .expect_value_eq(expected)
}
