mod concat;
mod destructure;

use nu_experimental::{ENFORCE_RUNTIME_ANNOTATIONS, REORDER_CELL_PATHS};
use nu_test_support::prelude::*;
use rstest::rstest;

#[test]
#[exp(REORDER_CELL_PATHS)]
fn assign_table_cell() -> Result {
    // ensure the experimental option is enabled for the regression case
    let code = "
        mut a = [[foo]; [bar]];
        $a.foo.0 = 'baz';
        $a.0.foo
    ";

    test().run(code).expect_value_eq("baz")
}

#[test]
#[exp(REORDER_CELL_PATHS)]
fn assign_table_cell_multiple_ints() -> Result {
    // path with more than one integer should still work when reordering
    let code = "
        mut a = [ [[foo]; [bar]] ];
        $a.0.0.foo = 'hi';
        $a.0.0.foo
    ";

    test().run(code).expect_value_eq("hi")
}

#[test]
#[exp(REORDER_CELL_PATHS)]
fn assign_table_cell_mixed_rows() -> Result {
    // regression: table with header then string rows should allow column access
    let code = "
        mut table = [ [foo]; ['a'] ['b'] ];
        $table.foo.0 = 'z';
        $table.foo.0
    ";

    test().run(code).expect_value_eq("z")
}

/// Field assignment on a mutable record (IR `update-var-cell-path` path).
#[test]
fn mut_record_field_assign() -> Result {
    let code = "
        mut r = {a: 1, b: 2}
        $r.a = 9
        $r == {a: 9, b: 2}
    ";

    test().run(code).expect_value_eq(true)
}

/// List element assignment on a mutable list.
#[test]
fn mut_list_index_assign() -> Result {
    let code = "
        mut l = [10 20 30]
        $l.1 = 99
        $l
    ";

    test().run(code).expect_value_eq([10, 99, 30])
}

/// Nested cell path assignment.
#[test]
fn mut_nested_field_assign() -> Result {
    let code = "
        mut r = {outer: {inner: 1}}
        $r.outer.inner = 42
        $r.outer.inner
    ";

    test().run(code).expect_value_eq(42)
}

/// Compound assignment still ends with in-place field update.
#[test]
fn mut_record_field_compound_assign() -> Result {
    let code = "
        mut r = {a: 5}
        $r.a += 3
        $r.a
    ";

    test().run(code).expect_value_eq(8)
}

/// Many field writes on a large payload (correctness of the hot path).
#[test]
fn mut_record_field_assign_many_times() -> Result {
    let code = "
        mut r = {a: (1..500 | each {|i| $i | into string} | str join)}
        for _ in 1..200 { $r.a = 'x' }
        $r.a
    ";

    test().run(code).expect_value_eq("x")
}

/// Compiler must emit `update-var-cell-path` for `$r.field = …` (not load+upsert+store).
#[test]
fn mut_field_assign_compiles_to_update_var_cell_path() -> Result {
    let code = "
        def __mut_field_assign_ir [] {
            mut r = {a: 1}
            $r.a = 2
            $r
        }
        view ir __mut_field_assign_ir
    ";

    let ir: String = test().run(code)?;
    assert!(
        ir.contains("update-var-cell-path"),
        "expected UpdateVarCellPath in IR, got:\n{ir}"
    );
    // The optimized path must not fall back to UpsertCellPath + StoreVariable on the var.
    assert!(
        !ir.contains("upsert-cell-path"),
        "expected no UpsertCellPath for simple mut field assign, got:\n{ir}"
    );
    Ok(())
}

/// `$x = ($x | …)` moves the value out of the variable, so that commands can change it in place.
#[test]
fn reassign_compiles_to_take_variable() -> Result {
    let ir: String = test().run("view ir { mut x = []; $x = ($x | append 1) }")?;
    assert!(ir.contains("take-variable"), "{ir}");
    assert!(!ir.contains("load-variable"), "{ir}");
    Ok(())
}

/// The variable must never be read, or left behind, while its value is moved out.
#[rstest]
#[case::several_commands("$x = ($x | append 2 | insert 2 3)", "[1, 2, 3]")]
#[case::used_twice("$x = ($x | append ($x | length))", "[1, 1]")]
#[case::row_condition("$x = ($x | append 2 | where $it in $x)", "[1]")]
#[case::row_condition_only("$x = ([1 2] | where $it in $x)", "[1]")]
#[case::copy("let copy = $x; $x = ($x | append 2); $x = $copy", "[1]")]
#[case::error_in_argument("try { $x = ($x | append (error make {msg: oops})) }", "[1]")]
#[case::error_in_command("try { $x = ($x | insert a 1) }", "[1]")]
#[case::break_in_argument("loop { $x = ($x | append (break)) }", "[1]")]
#[nu_test_support::test]
fn reassign_keeps_value(#[case] code: &str, #[case] expected: &str) -> Result {
    // In a custom command, since the value is only copied at the top level.
    test()
        .run(format!(
            "def f [] {{ mut x = [1]; {code}; $x | to nuon }}; f"
        ))
        .expect_value_eq(expected)
}

/// A sourced file runs on the same stack, so it can read the variable as well.
#[test]
fn reassign_keeps_value_for_sourced_file(playground: Playground) -> Result {
    playground.file("read_x.nu", "$x | length")?;
    test()
        .cwd(playground.path())
        .run("def f [] { mut x = [1 2]; $x = ($x | append (source read_x.nu)); $x }; f")
        .expect_value_eq([1, 2, 2])
}

/// At the top level, as in the REPL, the variable is still there after an error.
#[test]
fn reassign_at_top_level_keeps_value_on_error() -> Result {
    let mut tester = test();
    tester.run::<()>("mut x = [1]")?;
    tester.run("$x = ($x | insert a 1)").expect_shell_error()?;
    tester.run("$x").expect_value_eq([1])
}

/// `$x ++= …` and `$x += …` must update the variable without loading a copy of it first.
#[test]
fn compound_assign_compiles_to_update_var_binary_op() -> Result {
    let code = "
        def __compound_assign_ir [] {
            mut list = []
            mut text = ''
            mut rec = {a: []}
            for i in 1..3 { $list ++= [$i]; $text += 'x'; $rec.a ++= [$i] }
            $list
        }
        view ir __compound_assign_ir
    ";

    let ir: String = test().run(code)?;
    assert_eq!(ir.matches("update-var-binary-op").count(), 3, "{ir}");
    assert!(!ir.contains(" binary-op"), "{ir}");
    Ok(())
}

#[test]
fn compound_assign_in_loop() -> Result {
    let code = "
        mut list = []
        mut text = ''
        mut bin = 0x[]
        mut sum = 0
        for i in 1..3 { $list ++= [$i]; $text += $'($i)'; $bin ++= 0x[ff]; $sum += $i }
        [$list $text $bin $sum] | to nuon
    ";

    test()
        .run(code)
        .expect_value_eq(r#"[[1, 2, 3], "123", 0x[FFFFFF], 6]"#)
}

/// Appending in place must not change other variables that share the list.
#[test]
fn compound_assign_leaves_copies_alone() -> Result {
    let code = "
        mut a = [1]
        $a ++= [2]
        let copy = $a
        $a ++= [3]
        $a ++= $a
        [$copy $a] | to nuon
    ";

    test()
        .run(code)
        .expect_value_eq("[[1, 2], [1, 2, 3, 1, 2, 3]]")
}

/// `$x.field ++= …` appends in place as well, and falls back for anything but one existing value.
#[rstest]
#[case::nested("{a: [{b: [1]}]}", "$x.a.0.b ++= [2]", "{a: [[b]; [[1, 2]]]}")]
#[case::string("{a: x}", "$x.a += 'y'", "{a: xy}")]
#[case::number("{a: 1}", "$x.a += 2", "{a: 3}")]
#[case::case_insensitive("{Foo: [1]}", "$x.foo! ++= [2]", "{Foo: [1, 2]}")]
#[case::missing_field("{a: 1}", "try { $x.b ++= [2] }", "{a: 1}")]
#[case::copy("{a: [1]}", "let y = $x; $x.a ++= [2]; $x = $y", "{a: [1]}")]
#[case::inner_assign("{a: [1]}", "$x.a ++= ($x.a = [5]; [2])", "{a: [1, 2]}")]
#[case::same_field("{a: [1]}", "$x.a ++= $x.a", "{a: [1, 1]}")]
#[nu_test_support::test]
fn compound_assign_field(
    #[case] start: &str,
    #[case] code: &str,
    #[case] expected: &str,
) -> Result {
    test()
        .run(format!("mut x = {start}; {code}; $x | to nuon"))
        .expect_value_eq(expected)
}

/// The left side is the value from before anything on the right side is evaluated.
#[rstest]
#[case("mut x = 10; $x += ($x = 5; 1); $x")]
#[case("mut x = 10; $x += (if true { $x = 5; 1 }); $x")]
#[case("mut x = 10; mut y = 0; $x += ([$x, $y] = [5, 6]; 1); $x")]
#[nu_test_support::test]
fn compound_assign_uses_value_before_inner_assign(#[case] code: &str) -> Result {
    test().run(code).expect_value_eq(11)
}

#[test]
fn compound_assign_uses_value_before_sourced_assign(playground: Playground) -> Result {
    playground.file("set_x.nu", "$x = 5; 1")?;
    test()
        .cwd(playground.path())
        .run("mut x = 10; $x += (source set_x.nu); $x")
        .expect_value_eq(11)
}

#[test]
fn compound_assign_keeps_value_on_error() -> Result {
    let code = "
        mut a = [1]
        try { $a ++= [(error make {msg: oops})] }
        try { $a ++= ('x' | into value) }
        $a
    ";

    test().run(code).expect_value_eq([1])
}

#[test]
#[exp(ENFORCE_RUNTIME_ANNOTATIONS)]
fn compound_assign_checks_type() -> Result {
    let mut tester = test();
    tester.run::<()>("mut a: list<int> = [1]; $a ++= ('[2]' | from json)")?;
    tester
        .run("mut a: oneof<list<int>, list<string>> = [1]; $a ++= ['x']")
        .expect_error_code_eq("nu::shell::type_mismatch")?;
    tester
        .run("mut a: record<b: list<int>> = {b: [1]}; $a.b ++= ('[\"x\"]' | from json)")
        .expect_error_code_eq("nu::shell::type_mismatch")?;
    tester
        .run("mut a: list<int> = [1]; $a ++= ('[\"x\"]' | from json)")
        .expect_error_code_eq("nu::shell::type_mismatch")
}

/// A parameter that's read only once is moved out of its variable, so that commands can change it in
/// place.
#[rstest]
#[case::closure("{|it, acc| $acc | append $it }", 2)]
#[case::branch("{|x| if true { $x | append 1 } else { 2 } }", 1)]
#[case::read_twice("{|x| $x | append ($x | length) }", 0)]
#[case::loop_("{|x| for _ in 1..2 { $x | append 1 } }", 0)]
#[case::row_condition("{|x| $x | where $it in $x }", 0)]
#[nu_test_support::test]
fn parameter_read_once_compiles_to_take_variable(
    #[case] closure: &str,
    #[case] expected: usize,
) -> Result {
    let ir: String = test().run(format!("view ir {closure}"))?;
    assert_eq!(ir.matches("take-variable").count(), expected, "{ir}");
    Ok(())
}

#[test]
fn custom_command_parameter_compiles_to_take_variable() -> Result {
    let ir: String = test().run("def f [x] { $x | append 1 }; view ir f")?;
    assert!(ir.contains("take-variable"), "{ir}");
    Ok(())
}

/// A sourced file runs on the same stack, so it can read a parameter after the block's own read.
#[test]
fn moved_parameter_kept_for_sourced_file(playground: Playground) -> Result {
    playground.file("read_x.nu", "$x | length")?;
    test()
        .cwd(playground.path())
        .run("do {|x| $x | append (source read_x.nu) } [1 2]")
        .expect_value_eq([1, 2, 2])
}

/// The value a parameter was given must not change with it.
#[rstest]
#[case::append("$x | append 2")]
#[case::concat("$x ++ [2]")]
#[case::in_try("try { $x | append 2 }")]
#[nu_test_support::test]
fn moved_parameter_leaves_argument_alone(#[case] body: &str) -> Result {
    test()
        .run(format!(
            "def f [x] {{ {body} }}; let a = [1]; [(f $a) $a (f $a)] | to nuon"
        ))
        .expect_value_eq("[[1, 2], [1], [1, 2]]")
}

/// An assignment or `let` used as a statement leaves nothing to drain, so the compiler emits no
/// `load-literal nothing` + `drain` after it, including at the end of a loop body.
#[test]
fn statement_assignments_compile_without_drain() -> Result {
    let code = "
        def __statement_assign_ir [] {
            mut x = 1
            $x = 2
            while $x < 5 { $x += 1 }
            $x
        }
        view ir __statement_assign_ir
    ";

    let ir: String = test().run(code)?;
    assert!(!ir.contains("drain"), "expected no drain in IR, got:\n{ir}");
    assert!(
        !ir.contains("nothing"),
        "expected no nothing literal in IR, got:\n{ir}"
    );
    Ok(())
}

/// A drain that a branch jumps to stays, since the other branch's value still has to be drained.
#[test]
fn drain_after_branch_is_kept() -> Result {
    let code = "
        def __branch_drain_ir [] {
            if true { 1 } else { null }
            2
        }
        view ir __branch_drain_ir
    ";

    let ir: String = test().run(code)?;
    assert!(ir.contains("drain"), "expected a drain in IR, got:\n{ir}");
    Ok(())
}
