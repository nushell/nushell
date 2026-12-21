use indoc::indoc;
use nu_test_support::prelude::*;
use pretty_assertions::assert_matches;
use rstest::rstest;

#[test]
fn detect_columns_with_legacy() -> Result {
    test()
        .run_with_data("$in | detect columns", "c1 c2 c3 c4 c5\na b c d e")
        .expect_value_eq(test_table![
            ["c1", "c2", "c3", "c4", "c5"];
            ["a", "b", "c", "d", "e"]
        ])
}

#[rstest]
#[case::start("0..1", test_table![
    ["c1", "c3", "c4", "c5"];
    ["a b", "c", "d", "e"]
])]
#[case::negative("(-2)..(-1)", test_table![
    ["c1", "c2", "c3", "c4"];
    ["a", "b", "c", "d e"]
])]
#[case::open_ended("2..", test_table![
    ["c1", "c2", "c3"];
    ["a", "b", "c d e"]
])]
#[case::negative_end("3..-1", test_table![
    ["c1", "c2", "c3", "c4"];
    ["a", "b", "c", "d e"]
])]
// Ends that cross combine nothing.
#[case::ends_cross("(-1)..0", test_table![
    ["c1", "c2", "c3", "c4", "c5"];
    ["a", "b", "c", "d", "e"]
])]
// A range that ends before the first column combines nothing. These used to panic.
#[case::before_the_first_column("(-6)..(-6)", test_table![
    ["c1", "c2", "c3", "c4", "c5"];
    ["a", "b", "c", "d", "e"]
])]
#[case::up_to_before_the_first_column("(-9)..(-6)", test_table![
    ["c1", "c2", "c3", "c4", "c5"];
    ["a", "b", "c", "d", "e"]
])]
// A range whose end is below its start selects no columns, so it combines nothing too.
#[case::descending("1..0", test_table![
    ["c1", "c2", "c3", "c4", "c5"];
    ["a", "b", "c", "d", "e"]
])]
#[case::descending_exclusive("3..<1", test_table![
    ["c1", "c2", "c3", "c4", "c5"];
    ["a", "b", "c", "d", "e"]
])]
#[case::descending_negative("(-1)..(-2)", test_table![
    ["c1", "c2", "c3", "c4", "c5"];
    ["a", "b", "c", "d", "e"]
])]
fn detect_columns_with_legacy_and_flag_c(
    #[case] range: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    test()
        .run_with_data(
            format!("$in | detect columns --combine-columns {range}"),
            "c1 c2 c3 c4 c5\na b c d e",
        )
        .expect_value_eq(expected)
}

#[test]
fn detect_columns_range_stepping_down_is_an_error() -> Result {
    test()
        .run_with_data(
            "$in | detect columns --combine-columns 3..2..0",
            "c1 c2 c3 c4 c5\na b c d e",
        )
        .expect_error_code_eq("nu::shell::range_counts_up")
}

// Range errors come back as an error value in the row, as on main.
#[test]
fn detect_columns_rejects_stepped_range() -> Result {
    let row: Value = test().run_with_data(
        "$in | detect columns --combine-columns 0..2..4 | first",
        "c1 c2 c3 c4 c5\na b c d e",
    )?;
    let Value::Error { error, .. } = row else {
        panic!("expected an error value, got {row:?}");
    };
    assert_matches!(*error, ShellError::TypeMismatch { .. });
    Ok(())
}

#[test]
fn detect_columns_with_flag_c() -> Result {
    let input = indoc! {"
        total 284K
        drwxr-xr-x  2 root root 4.0K Mar 20 08:28 =
        drwxr-xr-x  4 root root 4.0K Mar 20 08:18 ~
        -rw-r--r--  1 root root 3.0K Mar 20 07:23 ~asdf
    "};

    test()
        .run_with_data("$in | detect columns -c 5..6 -s 1 --no-headers", input)
        .expect_value_eq(test_table![
            ["column0", "column1", "column2", "column3", "column4", "column5", "column7", "column8"];
            ["drwxr-xr-x", "2", "root", "root", "4.0K", "Mar 20", "08:28", "="],
            ["drwxr-xr-x", "4", "root", "root", "4.0K", "Mar 20", "08:18", "~"],
            ["-rw-r--r--", "1", "root", "root", "3.0K", "Mar 20", "07:23", "~asdf"]
        ])
}

#[test]
fn detect_columns_may_fail() -> Result {
    // Test case where column detection produces duplicate column names.
    // With our updated implementation, when detection fails due to mismatched
    // columns, data goes to "data" column instead of throwing an error.
    // But duplicate column headers still cause an error.
    test()
        .run_with_data(
            r#"try { $in | detect columns } catch { "failed" }"#,
            "cat cat\nkitty woof",
        )
        .expect_value_eq("failed")
}

// Test with iptab-like output containing box drawing characters.
// When column detection fails, all rows should be output in a consistent
// "data" column, preserving the original content including box characters.
#[rstest]
// All rows should be in the "data" column when detection fails (6 lines total).
#[case::all_rows_are_data("$in | detect columns | get data | length", 6)]
// The "data" column should contain the full original text, including 'addrs'.
#[case::preserves_header_text(
    r#"$in | detect columns | get data | any {|line| $line | str contains "addrs"}"#,
    true
)]
// Verify the box-only lines still have box characters (+ and -).
#[case::preserves_box_chars(
    r#"$in | detect columns | get data | any {|line| ($line | str contains "+") and ($line | str contains "-")}"#,
    true
)]
// Verify data lines preserve the pipe | characters.
#[case::preserves_pipes(
    r#"$in | detect columns | get data | where {|line| $line | str contains "addrs"} | first | str contains "|""#,
    true
)]
fn detect_columns_preserves_original_content_on_mismatch(
    #[case] code: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let input = indoc! {"
        +----------------------------------------------+
        | addrs   bits   pref   class  mask            |
        +----------------------------------------------+
        |     1      0    /32          255.255.255.255 |
        |     2      1    /31          255.255.255.254 |
        +----------------------------------------------+
    "};

    test().run_with_data(code, input).expect_value_eq(expected)
}

// When --ignore-box-chars is used, lines consisting entirely of box drawing
// characters should be ignored.
#[rstest]
// Without flag: separator line causes column mismatch, so all rows go to "data"
// (including the first line which is used as header attempt). Header is
// "col1 col2 col3" (3 cols), separator is "----+----+----" (1 col), so all 3
// rows go to "data" when the first data row does not match the header.
#[case::without_flag("$in | detect columns | get data? | length", 3)]
// With --ignore-box-chars flag: the separator line is ignored.
#[case::with_flag("$in | detect columns --ignore-box-chars | get col1 | first", "val1")]
fn detect_columns_ignore_box_chars_flag(
    #[case] code: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    let input = indoc! {"
        col1 col2 col3
        ----+----+----
        val1 val2 val3"};

    test().run_with_data(code, input).expect_value_eq(expected)
}

// Regression test for the panic reported when a data row contained a
// multibyte character (... ellipsis) and a header offset landed inside it.
// The command should complete successfully and provide the expected field.
#[test]
fn detect_columns_no_panic_with_multibyte_data() -> Result {
    let input = indoc! {"
        Name                   Id                                 Version      Match     Source
        katharsis              arghena.katharsis                  1.0.0-canar… Tag: rust winget
    "};

    test()
        .run_with_data(
            "$in | detect columns --ignore-box-chars | get Version | first",
            input,
        )
        .expect_value_eq("1.0.0-canar…")
}

// An ellipsis with no combining marks is one display column wide (but three bytes
// long). Column boundaries derived from the header must not drift after it.
#[rstest]
#[case::match_column("Match", "Tag: rust")]
#[case::source("Source", "winget")]
fn detect_columns_columns_stay_aligned_after_narrow_unicode(
    #[case] column: &str,
    #[case] expected: &str,
) -> Result {
    let input = indoc! {"
        Name                   Id                                 Version      Match     Source
        katharsis              arghena.katharsis                  1.0.0-canar… Tag: rust winget
    "};

    test()
        .run_with_data(
            format!("$in | detect columns --ignore-box-chars | get {column} | first"),
            input,
        )
        .expect_value_eq(expected)
}

// Control characters such as tab have no terminal width; counting them as one
// column keeps tab-separated rows splitting where they did before display-width
// alignment was introduced.
#[rstest]
#[case("ID\tNAME\n123\tfoo", test_table![
    ["ID", "NAME"];
    ["123", "foo"]
])]
#[case("A\tBB\tC\nxx\tyy\tz", test_table![
    ["A", "BB", "C"];
    ["xx", "yy", "z"]
])]
fn detect_columns_tab_separated_input(
    #[case] input: &str,
    #[case] expected: impl IntoValue,
) -> Result {
    test()
        .run_with_data("$in | detect columns --ignore-box-chars", input)
        .expect_value_eq(expected)
}

// A header such as "Mounted on" can have two words above one value (#17477).
#[rstest]
#[case::trailing("2..3")]
#[case::negative("(-2)..(-1)")]
#[case::open_ended("2..")]
fn detect_columns_combine_multiword_header(#[case] range: &str) -> Result {
    let input = indoc! {"
        Filesystem      Size Mounted on
        tmpfs           7.7G /dev/shm
        efivarfs        192K /sys/firmware/efi/efivars
        /dev/nvme0n1p2 1022M /boot
    "};
    test()
        .run_with_data(
            format!("$in | detect columns --combine-columns {range}"),
            input,
        )
        .expect_value_eq(test_table![
            ["Filesystem", "Size", "Mounted"];
            ["tmpfs", "7.7G", "/dev/shm"],
            ["efivarfs", "192K", "/sys/firmware/efi/efivars"],
            ["/dev/nvme0n1p2", "1022M", "/boot"]
        ])
}

#[test]
fn detect_columns_combine_uses_display_width() -> Result {
    let input = indoc! {"
        Filesystem          Size  Used Avail Use% Mounted on
        devtmpfs            787M     0  787M   0% /dev
        //nas/Médias        1.8T     0  1.8T   0% /mnt/empty
        //nas/写真          1.8T  1.2T  600G   1% /mnt/photos
    "};
    test()
        .run_with_data("$in | detect columns -c 5..6", input)
        .expect_value_eq(test_table![
            ["Filesystem", "Size", "Used", "Avail", "Use%", "Mounted"];
            ["devtmpfs", "787M", "0", "787M", "0%", "/dev"],
            ["//nas/Médias", "1.8T", "0", "1.8T", "0%", "/mnt/empty"],
            ["//nas/写真", "1.8T", "1.2T", "600G", "1%", "/mnt/photos"]
        ])
}

#[test]
fn detect_columns_combine_header_keeps_following_columns() -> Result {
    test()
        .run_with_data(
            "$in | detect columns -c 1..2",
            "Id First name City\n1        Ada  London\n2  Grace Lee  NewYork",
        )
        .expect_value_eq(test_table![
            ["Id", "First", "City"];
            ["1", "Ada", "London"],
            ["2", "Grace Lee", "NewYork"]
        ])
}

#[rstest]
#[case::without_range("detect columns")]
#[case::no_header("detect columns --no-headers -c 1..2")]
#[case::wrong_width("detect columns -c 0..2")]
fn detect_columns_unexplained_mismatch_preserves_input(#[case] command: &str) -> Result {
    test()
        .run_with_data(
            format!("$in | {command} | get data"),
            "Id First name City\n1 Ada London",
        )
        .expect_value_eq(vec!["Id First name City", "1 Ada London"])
}

#[test]
fn detect_columns_combine_preserves_separator_lines() -> Result {
    test()
        .run_with_data(
            "$in | detect columns -c 0..1 | get data",
            "a b\n---+---\n1 2",
        )
        .expect_value_eq(vec!["a b", "---+---", "1 2"])
}

#[test]
fn detect_columns_combine_accepts_short_rows_after_full_rows() -> Result {
    let input = indoc! {"
        Filesystem Size Mounted on
        foo          1G /mnt/My Drive
        tmpfs      7.7G /dev/shm
    "};
    test()
        .run_with_data("$in | detect columns -c 2..3", input)
        .expect_value_eq(test_table![
            ["Filesystem", "Size", "Mounted"];
            ["foo", "1G", "/mnt/My Drive"],
            ["tmpfs", "7.7G", "/dev/shm"]
        ])
}

#[rstest]
#[case::wrong_range(
    "0..1",
    "Filesystem      Size  Used Avail Use% Mounted on",
    "devtmpfs        787M     0  787M   0% /dev"
)]
#[case::split_date(
    "2..3",
    "Generation  Build-date           NixOS version           Kernel  Configuration Revision  Specialisation  Current",
    "113         2026-02-10 15:29:01  26.05.20260208.d6c7193  6.18.9  Unknown                 []              True"
)]
fn detect_columns_combine_rejects_misaligned_fields(
    #[case] range: &str,
    #[case] header: &str,
    #[case] row: &str,
) -> Result {
    test()
        .run_with_data(
            format!("$in | detect columns -c {range} | get data"),
            format!("{header}\n{row}"),
        )
        .expect_value_eq([header, row])
}

#[test]
fn detect_columns_combine_checks_alignment_on_each_short_row() -> Result {
    test()
        .run_with_data(
            "$in | detect columns -c 1..2 | last | get data",
            "Id First name City\n1  Ada        London\n2 Grace Rome",
        )
        .expect_value_eq("2 Grace Rome")
}
