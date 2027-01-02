use nu_test_support::prelude::*;

#[test]
fn by_invalid_types() -> Result {
    let code = r#"
        open cargo_sample.toml --raw
        | echo ["foo" 1]
        | sort
    "#;

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq((1, "foo"))
}

#[test]
fn sort_primitive_values() -> Result {
    let code = "
        open cargo_sample.toml --raw
        | lines
        | skip 1
        | first 6
        | sort
        | first
    ";

    test()
        .cwd("tests/fixtures/formats")
        .run(code)
        .expect_value_eq(r#"authors = ["The Nushell Project Developers"]"#)
}

#[test]
fn sort_table() -> Result {
    // if a table's records are compared directly rather than holistically as a table,
    // [100, 10, 5] will come before [100, 5, 8] because record comparison
    // compares columns by alphabetical order, so price will be checked before quantity
    let code = "[[id, quantity, price]; [100, 10, 5], [100, 5, 8], [100, 5, 1]] | sort | to nuon";

    test()
        .run(code)
        .expect_value_eq("[[id, quantity, price]; [100, 5, 1], [100, 5, 8], [100, 10, 5]]")
}

#[test]
fn sort_different_types() -> Result {
    let code = "[a, 1, b, 2, c, 3, [4, 5, 6], d, 4, [1, 2, 3]] | sort | to json --raw";

    let json_output = r#"[1,2,3,4,"a","b","c","d",[1,2,3],[4,5,6]]"#;
    test().run(code).expect_value_eq(json_output)
}

#[test]
fn sort_natural() -> Result {
    let code = "['1' '2' '3' '4' '5' '10' '100'] | sort -n";

    test()
        .run(code)
        .expect_value_eq(["1", "2", "3", "4", "5", "10", "100"])
}

#[test]
fn sort_record_natural() -> Result {
    let code = "{10:0,99:0,1:0,9:0,100:0} | sort -n | to nuon";

    test()
        .run(code)
        .expect_value_eq(r#"{"1": 0, "9": 0, "10": 0, "99": 0, "100": 0}"#)
}

#[test]
fn sort_record_insensitive() -> Result {
    let code = "{abe:1,zed:2,ABE:3} | sort -i | to nuon";

    test().run(code).expect_value_eq("{abe: 1, ABE: 3, zed: 2}")
}

#[test]
fn sort_record_insensitive_reverse() -> Result {
    let code = "{abe:1,zed:2,ABE:3} | sort -ir | to nuon";

    test().run(code).expect_value_eq("{zed: 2, ABE: 3, abe: 1}")
}

#[test]
fn sort_record_values_natural() -> Result {
    let code = r#"{1:"1",2:"2",4:"100",3:"10"} | sort -vn | to nuon"#;

    test()
        .run(code)
        .expect_value_eq(r#"{"1": "1", "2": "2", "3": "10", "4": "100"}"#)
}

#[test]
fn sort_record_values_insensitive() -> Result {
    let code = "{1:abe,2:zed,3:ABE} | sort -vi | to nuon";

    test()
        .run(code)
        .expect_value_eq(r#"{"1": abe, "3": ABE, "2": zed}"#)
}

#[test]
fn sort_record_values_insensitive_reverse() -> Result {
    let code = "{1:abe,2:zed,3:ABE} | sort -vir | to nuon";

    test()
        .run(code)
        .expect_value_eq(r#"{"2": zed, "3": ABE, "1": abe}"#)
}

#[test]
fn sort_empty() -> Result {
    let code = "[] | sort | to nuon";

    test().run(code).expect_value_eq("[]")
}

#[test]
fn sort_records_with_prefix_columns() -> Result {
    let code = "
        1..7
        | each { [{a: 3, b: 1}, {a: 1, c: 1}, {a: 2}, {a: 1, c: 1}] }
        | flatten
        | append 0
        | sort
        | each { to nuon }
        | uniq
    ";

    test()
        .run(code)
        .expect_value_eq(["0", "{a: 2}", "{a: 3, b: 1}", "{a: 1, c: 1}"])
}

#[test]
fn sort_records_without_shared_columns() -> Result {
    let code = "[{b: 1} {a: 2} {} {a: 1}] | sort | each { to nuon }";

    test()
        .run(code)
        .expect_value_eq(["{}", "{a: 1}", "{a: 2}", "{b: 1}"])
}

#[test]
fn sort_by_records_with_prefix_columns() -> Result {
    let code = "
        1..7
        | each { [{k: {a: 3, b: 1}}, {k: {a: 1, c: 1}}, {k: {a: 2}}, {k: {a: 1, c: 1}}] }
        | flatten
        | sort-by k
        | get k
        | each { to nuon }
        | uniq
    ";

    test()
        .run(code)
        .expect_value_eq(["{a: 2}", "{a: 3, b: 1}", "{a: 1, c: 1}"])
}

#[rstest::rstest]
#[case::list("[$x]")]
#[case::record("{a: $x}")]
#[case::record_of_lists("{a: [$x]}")]
fn sort_by_key_with_nan_inside(#[case] key: &str) -> Result {
    let code = format!("[3.0 NaN 1.0 2.0] | sort-by {{|x| {key} }} | to nuon");

    test().run(code).expect_value_eq("[1.0, 2.0, 3.0, NaN]")
}

#[test]
fn sort_lists_with_nan_next_to_range() -> Result {
    test()
        .run("[[NaN] 1..2 [0.5]] | sort | to nuon")
        .expect_value_eq("[[0.5], 1..2, [NaN]]")
}

#[test]
fn sort_lists_with_semver_next_to_string() -> Result {
    // Text comes before versions, so the second items must not decide.
    test()
        .run("[[latest b] [('1.0.0' | into semver) a]] | sort | each { last } | to nuon")
        .expect_value_eq("[b, a]")
}

#[test]
fn sort_versions_next_to_text() -> Result {
    let code = "
        [('2.0.0' | into semver) '10.0.0' ('1.0.0' | into semver) '3.0.0']
        | sort
        | each { into string }
    ";

    test()
        .run(code)
        .expect_value_eq(["10.0.0", "3.0.0", "1.0.0", "2.0.0"])
}

#[rstest::rstest]
#[case::plain("$x")]
#[case::list("[$x]")]
#[case::record("{a: $x}")]
fn sort_many_versions_next_to_text_without_panicking(#[case] key: &str) -> Result {
    // Sorting only panics with more than 20 items.
    let code = format!(
        "
        1..21
        | each {{|i|
            let version = $'($i * 11 mod 22).0.0'
            if $i mod 3 == 0 {{ $version }} else {{ $version | into semver }}
        }}
        | sort-by {{|x| {key} }}
        | length
    "
    );

    test().run(code).expect_value_eq(21)
}

#[test]
fn sort_float_ranges_next_to_list() -> Result {
    // 0.1 + 0.2 and 0.3 must compare the same way in ranges and in lists, or sorting this panics.
    let code = "
        let values = [((0.1 + 0.2)..2.0) (0.3..2.0) [0.3 1.3]]
        1..30 | each {|i| $values | get ($i * 5 mod 11 mod 3) } | sort | length
    ";

    test().run(code).expect_value_eq(30)
}

#[test]
fn sort_matrices_with_no_order_between_them() -> Result {
    // [1 2] and [2 0] have no order as matrices, so they sort like lists. This used to panic.
    let code = "
        1..30
        | each {|i| [[($i * 11 mod 31) ($i mod 3)]] | into matrix }
        | sort
        | each { matrix into-nu | get 0.0 | into int }
    ";

    test()
        .run(code)
        .expect_value_eq((1..=30).collect::<Vec<i64>>())
}
