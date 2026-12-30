//! Where the cursor is, in code that is not finished: what is offered depends on reading the
//! unfinished part right.

use super::shell::Shell;
use rstest::rstest;

/// A variable is offered inside every block that is still open around the cursor, however the
/// blocks are nested and whatever they belong to.
#[rstest]
#[case::a_closure("do { let foo_bar = 1; $foo_⌶")]
#[case::nested_closures("do { let foo_bar = 1; do { $foo_⌶")]
#[case::an_attribute("@example 'x' { let foo_bar = 1; $foo_⌶")]
#[case::a_closure_in_an_attribute("@example 'x' { let foo_bar = 1; do { $foo_⌶")]
#[case::an_attribute_in_a_module("module m {\n@example 'x' { let foo_bar = 1; do { $foo_⌶")]
#[case::after_a_command_of_the_module(
    "module m {\nexport def sub [] {}\n@example 'x' { let foo_bar = 1; do { $foo_⌶"
)]
fn a_variable_is_offered_in_unfinished_blocks(#[case] line: &str) {
    Shell::new().at(line).offers(&["$foo_bar"]);
}

/// A line of its own begins a statement, whatever the line before it was.
#[rstest]
#[case::after_a_statement("ls\nis-te⌶")]
#[case::indented("ls\n    is-te⌶")]
#[case::after_a_comment("ls # all of it\nis-te⌶")]
#[case::in_a_block("do {\n    ls\n    is-te⌶")]
fn a_new_line_begins_a_command(#[case] line: &str) {
    Shell::new().at(line).ranks(&["is-terminal"]);
}

/// Braces still being written are what their first word makes them, a closure as `{ a` is, so
/// what begins a command is offered at once and not only once a letter is typed.
#[rstest]
#[case::alone("{ ⌶")]
#[case::after_a_command("ls { ⌶")]
#[case::after_words_that_are_no_call("1.5 std def {  ⌶")]
fn empty_braces_begin_a_command(#[case] line: &str) {
    Shell::new().at(line).includes(&["is-terminal"]);
}

/// Inside parentheses a new line is a space, and what follows it goes on with the command. A
/// block in the parentheses has lines of its own.
#[test]
fn a_new_line_in_parentheses_goes_on_with_the_command() {
    let shell = Shell::new();
    shell.at("(ls\n    --al⌶").offers(&["--all"]);
    shell.at("(ls\n    | enum⌶").offers(&["enumerate"]);
    shell.at("(ls\n    is-te⌶").excludes(&["is-terminal"]);
    shell
        .at("(do {\n    ls\n    is-te⌶")
        .ranks(&["is-terminal"]);
}

/// After the colon of what is declared comes a type, and none of those only a program's word has.
#[rstest]
#[case::a_variable("let x: du⌶")]
#[case::a_parameter("def f [x: du⌶")]
#[case::a_parameter_after_a_record("def f [x = {a: 1}, y: du⌶")]
#[case::a_field_of_a_record("def f [x: record<a: du⌶")]
#[case::a_parameter_of_a_closure("do {|x: du⌶")]
fn a_declaration_takes_a_type(#[case] line: &str) {
    Shell::new().at(line).ranks(&["duration"]);
}

/// After the colon in a record comes a value.
#[test]
fn a_key_of_a_default_takes_no_type() {
    let line = "def f [--opts = {verbose: du⌶";
    Shell::new().at(line).excludes(&["duration"]);
}

/// A comment is not code, and a `#` is not always a comment.
#[test]
fn nothing_is_offered_in_a_comment() {
    let shell = Shell::new();
    for line in [
        "ls # is-te⌶",
        "# @⌶",
        "ls | each { # is-te⌶",
        "$\"(ls # is-te⌶",
    ] {
        shell.at(line).offers(&[]);
    }
    shell.at("ls '#' | enum⌶").offers(&["enumerate"]);
    shell.at("ls a#b | enum⌶").offers(&["enumerate"]);
}

/// A `(` holds code wherever it is. The parser gives up on some of what an unfinished line
/// leaves it with, and the group is still read.
#[rstest]
#[case::a_condition("if not (ls | enum⌶")]
#[case::a_later_condition("if true { } else if not (ls | enum⌶")]
#[case::what_a_loop_is_over("for row in (ls | enum⌶")]
#[case::an_operand("if $nu.pid == (ls | enum⌶")]
#[case::inside_a_block("for row in (ls) { while not (ls | enum⌶")]
#[case::inside_a_list("if not [(ls | enum⌶")]
#[case::in_a_string("if not $\"count: (ls | enum⌶")]
#[case::after_a_group_that_is_closed("if not $\"(ls | length) of (ls | enum⌶")]
#[case::the_end_of_a_range("for index in 0..<(ls | enum⌶")]
#[case::the_value_of_a_flag("ls --exclude=(ls | enum⌶")]
fn an_open_group_is_read_as_code(#[case] line: &str) {
    Shell::new().at(line).offers(&["enumerate"]);
}

/// What is around such a group is still there: the variables of the blocks it is in.
#[test]
fn an_open_group_sees_the_variables_around_it() {
    let shell = Shell::new();
    shell
        .at("def f [foo_bar: int] { if not ($foo_⌶")
        .offers(&["$foo_bar"]);
    shell
        .at("def f [] {\n    let foo_bar = 1\n    for row in ($foo_⌶")
        .offers(&["$foo_bar"]);
}

/// A keyword that has no block yet has all of its condition, so the row a closure is given is
/// known in it.
#[rstest]
#[case::a_condition("ls | each {|row| if ($row.na⌶")]
#[case::negated("ls | each {|row| if not ($row.na⌶")]
#[case::after_another("ls | each {|row| if true and ($row.na⌶")]
#[case::what_a_loop_is_over("ls | each {|row| for x in ($row.na⌶")]
#[case::in_a_condition_of_its_own("if not (ls | each {|row| if not ($row.na⌶")]
fn a_row_is_known_in_an_unfinished_condition(#[case] line: &str) {
    Shell::new().at(line).offers(&["name"]);
}

/// What is assigned is a pipeline with nothing written around it, so the line goes on with the
/// pipeline and not with the assignment.
#[rstest]
#[case::a_command_of_it("let joined = [a b] | str ⌶", "str join")]
#[case::to_the_environment("$env.joined = [a b] | str ⌶", "str join")]
#[case::in_a_block("do { let joined = [a b] | str ⌶", "str join")]
#[case::an_operator_of_it("let count = 1 ⌶", "==")]
#[case::an_argument_of_it("let shown = ls --al⌶", "--all")]
fn an_assignment_goes_on_with_its_pipeline(#[case] line: &str, #[case] offered: &str) {
    Shell::new().at(line).includes(&[offered]);
}

/// A command begins where code does: after what opens a group or a block and a space, and
/// after a bar. Right at the brace nothing is typed yet of what it holds, which may be a
/// record or the parameters of a closure.
#[rstest]
#[case::in_a_group("(⌶", true)]
#[case::after_a_bar_in_a_group("(ls | ⌶", true)]
#[case::in_a_block("do { ⌶", true)]
#[case::in_a_block_of_a_keyword("if true { ⌶", true)]
#[case::in_a_block_of_try("try { ⌶", true)]
#[case::after_the_parameters_of_a_closure("ls | each {|x| ⌶", true)]
#[case::in_a_group_of_a_string("$\"abc (⌶", true)]
#[case::right_at_a_brace("do {⌶", false)]
#[case::right_at_the_parameters("ls | each {|x|⌶", false)]
#[case::at_the_value_of_a_key("{a: ⌶", false)]
fn a_command_begins_where_code_does(#[case] line: &str, #[case] begins: bool) {
    let asked = Shell::new().at(line);
    if begins {
        asked.includes(&["ls", "each"]);
    } else {
        asked.excludes(&["ls"]);
    }
}

/// A `{` that is not closed holds what was typed after it, whatever it is the value of.
#[rstest]
#[case::a_value_of_any_kind("ls | insert kind { ge⌶")]
#[case::right_after_it("ls | insert kind {ge⌶")]
#[case::what_is_assigned("let kind = { ge⌶")]
fn an_open_brace_is_read_as_code(#[case] line: &str) {
    Shell::new().at(line).ranks(&["get"]);
}

/// The words a keyword goes on with are offered where they go, and once.
#[rstest]
#[case::as_it_is_typed("if true { } el⌶", &["else"])]
#[case::after_a_block("if true { } ⌶", &["else"])]
#[case::what_a_loop_is_over("for row ⌶", &["in"])]
#[case::either("try { } ⌶", &["catch", "finally"])]
#[case::the_one_that_is_left("try { } catch { } ⌶", &["finally"])]
#[case::none_that_is_left("if true { } else { } ⌶", &[])]
#[case::a_word_that_waits_for_what_it_takes("try { } catch ⌶", &[])]
fn a_keyword_offers_the_words_it_goes_on_with(#[case] line: &str, #[case] words: &[&str]) {
    Shell::new().at(line).offers(words);
}

/// An operator is offered for the operand it would bind to, which its precedence decides: `and`
/// joins what is true or false, so it joins a comparison and not the number that was compared,
/// and what binds tighter than the comparison goes on with the number.
#[rstest]
#[case::a_condition("if $ok a⌶", &["and"])]
#[case::a_number("if $count bit-a⌶", &["bit-and"])]
#[case::what_a_loop_goes_over("for n in 1..$count i⌶", &["in"])]
#[case::what_is_negated("not $ok a⌶", &["and"])]
#[case::what_was_compared("if $count == 1 a⌶", &["and"])]
#[case::compared_in_a_statement("$count == 1 a⌶", &["and"])]
#[case::compared_in_a_closure("do { $count == 1 a⌶", &["and"])]
#[case::compared_in_parentheses("($count == 1 a⌶", &["and"])]
#[case::compared_after_another("$ok and $count == 1 x⌶", &["xor"])]
#[case::the_number_that_was_compared("$count == 1 mo⌶", &["mod"])]
#[case::the_number_that_was_added("$count == 1 + 2 mo⌶", &["mod"])]
#[case::a_sum("$count + 1 bit-a⌶", &["bit-and"])]
#[case::what_is_true_of_a_number("$ok and $count bit-a⌶", &["bit-and"])]
fn an_operator_is_offered_for_what_it_binds_to(#[case] line: &str, #[case] operators: &[&str]) {
    Shell::new()
        .by_prefix()
        .with_source("const ok = true; const count = 1")
        .at(line)
        .offers(operators);
}

/// What follows an expression that is finished is every operator that could go on with it, the
/// ones that take all of it first.
#[test]
fn a_finished_expression_goes_on_with_any_operand_of_it() {
    let asked = Shell::new()
        .with_source("const count = 1")
        .at("$count == 1 ⌶");
    asked.ranks(&["and", "or", "xor", "==", "!=", "in", "not-in"]);
    asked.includes(&["+", "*", "mod"]);
    asked.excludes(&["bit-and", "<", "=~", "="]);
}

/// A `(` in a string is text, unless the string is one that holds code.
#[rstest]
#[case::a_plain_string("if not \"(ls | enum⌶")]
#[case::escaped("if not $\"\\(ls | enum⌶")]
fn a_parenthesis_that_is_text_is_not_code(#[case] line: &str) {
    Shell::new().at(line).excludes(&["enumerate"]);
}

/// An attribute is a call that ends with its line: its name is completed after the `@`, what
/// follows the name on the line is its arguments, and what it is for comes on a line after.
#[test]
fn an_attribute_is_a_call_that_ends_with_its_line() {
    let shell = Shell::new();
    shell.at("@dep⌶").offers(&["deprecated"]);
    shell.at("@ dep⌶").offers(&[]);
    shell.at("ls\n@dep⌶").offers(&["deprecated"]);
    assert_eq!(
        shell.at("@dep⌶ --since 1.0.0").taking("deprecated"),
        "@deprecated⌶ --since 1.0.0"
    );

    shell.at("@example 'x' { 1 } --res⌶").offers(&["--result"]);
    shell.at("@example 'x' { ls | enum⌶").offers(&["enumerate"]);
    shell
        .at("@example 'x' { 1 } ⌶")
        .excludes(&["def", "extern"]);

    let items = ["def", "export def", "export extern", "extern"];
    shell.at("@example 'x' { 1 }\n⌶").offers(&items);
    shell
        .at("@deprecated\n@example 'x' { 1 }\n  ⌶")
        .offers(&items);
    for exported in ["exp⌶", "export ⌶"] {
        shell
            .at(&format!("@example 'x' {{ 1 }}\n{exported}"))
            .offers(&["export def", "export extern"]);
    }
    shell.at("@example 'x' { 1 }\nexport def ⌶").offers(&[]);

    // A line that is empty ends the attributes, and so does the definition.
    shell
        .at("@example 'x' { 1 }\n\nis-te⌶")
        .ranks(&["is-terminal"]);
    shell
        .at("@example 'x' { 1 }\ndef f [] { }\nis-te⌶")
        .ranks(&["is-terminal"]);

    // In parentheses a line goes on to the next, and so does the attribute.
    for line in ["(@example 'x' { 1 }\n⌶", "(@complete mut\nd⌶"] {
        shell.at(line).excludes(&items);
    }
    shell.at("(@example 'x' { 1 };⌶").offers(&items);
}

/// The word at the cursor names a command where one is run, and is given to one elsewhere, by
/// what is written before it.
#[rstest]
// A sigil says which commands the word it is for can name. After a `%` it is one that is built
// in, whether or not a space is between them, and none that is defined, however well its name is
// matched. A file is no command.
#[case::against_the_sigil("%l⌶", &["ls", "last", "lines"], &["lister", "list.txt"])]
#[case::a_space_after_it("% l⌶", &["ls", "last", "lines"], &["lister", "list.txt"])]
#[case::nothing_after_it("% ⌶", &["ls", "last", "lines"], &["lister", "list.txt"])]
#[case::a_sigil_after_a_bar("ls | % l⌶", &["ls", "last", "lines"], &["lister", "list.txt"])]
#[case::a_sigil_and_in_a_word("% l⌶s", &["ls", "last", "lines"], &["lister", "list.txt"])]
// What the parser cannot read is still read by its words: the word after a bar names a command,
// and a later word is what the blank before it is.
#[case::after_a_bar("= | l⌶", &["ls", "lister"], &["list.txt"])]
#[case::after_a_bar_and_nothing("= | ⌶", &["ls", "lister"], &["list.txt"])]
#[case::on_the_next_line("=\n|\tl⌶", &["ls", "lister"], &["list.txt"])]
#[case::after_a_shell_and("&& l⌶", &["ls", "lister"], &["list.txt"])]
#[case::after_two_bars_that_are_a_word("|| l⌶", &["list.txt"], &["ls", "lister"])]
#[case::after_two_bars_and_nothing("|| ⌶", &["list.txt"], &["ls", "lister"])]
#[case::a_later_word("= l⌶", &["list.txt"], &["ls", "lister"])]
#[case::a_later_word_and_nothing("= ⌶", &["list.txt"], &["ls", "lister"])]
// A comment is blank between two words, and a line of parentheses that ends in one goes on with
// the next; a `#` in a string begins none.
#[case::after_a_comment("(ls  # all\nl⌶", &["list.txt"], &["ls", "lister"])]
#[case::after_a_comment_and_nothing("(ls  # all\n⌶", &["list.txt"], &["ls", "lister"])]
#[case::after_a_bar_and_a_comment("(ls | # all\n⌶", &["ls", "lister"], &["list.txt"])]
#[case::a_hash_in_a_string("\"a #b\" | l⌶", &["ls", "lister"], &["list.txt"])]
// The environment a command is run in is set before it, and the command is named after: with a
// letter of it typed or none.
#[case::after_a_variable("A=b ⌶", &["ls", "lister"], &["list.txt"])]
#[case::after_an_empty_variable("A= ⌶", &["ls", "lister"], &["list.txt"])]
#[case::after_several("A=b C='d e' ⌶", &["ls", "lister"], &["list.txt"])]
#[case::after_a_variable_in_a_pipeline("ls | A=b ⌶", &["ls", "lister"], &["list.txt"])]
#[case::a_letter_after_a_variable("A=b l⌶", &["ls", "lister"], &["list.txt"])]
fn a_word_names_a_command_or_is_given_to_one(
    #[case] line: &str,
    #[case] offered: &[&str],
    #[case] kept_back: &[&str],
) {
    Shell::new()
        .with_files(&["list.txt"])
        .with_source("def lister [] {}")
        .at(line)
        .includes(offered)
        .excludes(kept_back);
}

/// `else` follows the block of an `if`, and not a word that was to be the block and is none.
#[rstest]
#[case::after_the_block("if true { } e⌶", &["else"])]
#[case::after_the_block_and_nothing("if true { } ⌶", &["else"])]
#[case::after_no_block("if true => e⌶", &[])]
#[case::after_no_block_and_nothing("if true => ⌶", &[])]
fn else_follows_a_block(#[case] line: &str, #[case] offered: &[&str]) {
    Shell::new().by_prefix().at(line).offers(offered);
}

/// A `%` is read with the word after it on its line. The line after it names any command.
#[rstest]
#[case::before_any_of_it_is_typed("%\n⌶")]
#[case::a_letter_of_it("%\nl⌶")]
fn a_percent_says_nothing_of_the_next_line(#[case] line: &str) {
    Shell::new()
        .with_source("def lister [] {}")
        .at(line)
        .includes(&["ls", "lister"]);
}

/// A program is written against its `^`. After a `^` and a space is what the program is given,
/// and the program has no name: no command is offered where none is read.
#[test]
fn an_argument_is_written_after_a_caret_and_a_space() {
    Shell::new()
        .with_files(&["list.txt"])
        .at("^ l⌶")
        .offers(&["list.txt"]);
}

/// A head that names a command is gone on from with the words of its subcommands, which are
/// all it takes. A head that names nothing takes files, as a program would.
#[rstest]
#[case::the_words_of_a_command("at-most on⌶", &["at-most once"])]
#[case::the_words_in_capitals("AT-MOST on⌶", &["at-most once"])]
#[case::the_first_word_of_a_command("at-most ⌶", &["at-most once"])]
#[case::a_program_and_a_space("at ⌶", &["alpha"])]
#[case::a_program_and_a_word("at a⌶", &["alpha"])]
fn a_command_of_several_words_is_named_by_its_words(#[case] line: &str, #[case] offered: &[&str]) {
    Shell::new()
        .by_prefix()
        .with_files(&["alpha"])
        .with_source("def 'at-most once' [] {}")
        .at(line)
        .offers(offered);
}

/// Words that name nothing may be a slip of the name of a command. What they are corrected to
/// takes the place of all of them, and is offered beside the files a program would take, never
/// instead of them.
#[test]
fn a_slip_of_a_command_is_corrected_beside_the_files_a_program_takes() {
    let shell = Shell::new()
        .with_files(&["tree"])
        .with_source("def 'strip tags' [] {}");
    let asked = shell.at("st t⌶");
    asked.ranks(&["tree", "str trim"]).includes(&["strip tags"]);
    assert_eq!(asked.taking("str trim"), "str trim ⌶");
    assert_eq!(asked.taking("tree"), "st tree ⌶");
    shell.by_prefix().at("st t⌶").offers(&["tree"]);
}
