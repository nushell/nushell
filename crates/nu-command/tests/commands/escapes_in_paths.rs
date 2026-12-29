//! A file name can contain escape sequences. The file commands have to use it as it is: without the
//! escapes, it's the name of another file (#6315).

use nu_test_support::prelude::*;
use rstest::rstest;
use std::fs;

const PLAIN: &str = "red";
const COLORED: &str = "\x1b[31mred";

/// Every case works on the colored name in `$name`, next to a file or folder called `red`. It also
/// has to work if the name is written in place of `$name`, where it's read as a glob pattern.
#[rstest]
#[case::ls("ls $name | get size | $in == [7B]")]
#[case::ls_directory("ls --directory $name | get size | $in == [7B]")]
#[case::open("open --raw $name | $in == colored")]
#[case::rm("rm $name; glob * | path basename | $in == [red]")]
#[case::cp("cp $name copy; open --raw copy | $in == colored")]
#[case::cp_target("cp --force red $name; open --raw $name | $in == plain")]
#[case::mv("mv $name moved; open --raw moved | $in == colored")]
#[case::mv_target("mv --force red $name; open --raw $name | $in == plain")]
#[nu_test_support::test]
fn file_name_with_escapes_is_used_as_it_is(
    #[ignore] playground: Playground,
    #[case] code: &str,
) -> Result {
    fs::write(playground.path().join(PLAIN), "plain")?;
    fs::write(playground.path().join(COLORED), "colored")?;

    test()
        .cwd(playground.path())
        .run(format!("let name = $'(ansi red)red'; {code}"))
        .expect_value_eq(true)?;

    fs::write(playground.path().join(PLAIN), "plain")?;
    fs::write(playground.path().join(COLORED), "colored")?;
    let _ = fs::remove_file(playground.path().join("moved"));
    test()
        .cwd(playground.path())
        .run(code.replace("$name", "$'(ansi red)red'"))
        .expect_value_eq(true)
}

#[test]
fn cd_uses_a_name_with_escapes_as_it_is(playground: Playground) -> Result {
    playground.dir(PLAIN)?;
    playground.dir(COLORED)?;

    test()
        .cwd(playground.path())
        .run("let name = $'(ansi red)red'; cd $name; $env.PWD | path basename | $in == $name")
        .expect_value_eq(true)
}

#[test]
fn ls_lists_a_directory_with_escapes_in_its_name(playground: Playground) -> Result {
    playground.file(format!("{COLORED}/inner.txt"), "")?;

    test()
        .cwd(playground.path())
        .run("ls $'(ansi red)red' | get name | each { path basename }")
        .expect_value_eq(["inner.txt"])
}
