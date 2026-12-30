//! What taking an offer does to the line: the word it replaces, and what it leaves before the
//! cursor for what is typed next.

use super::shell::{Shell, dir};
use rstest::rstest;

/// Files in directories, and commands whose completers say what follows their values.
fn shell() -> Shell {
    Shell::new()
        .with_files(&["crates/cli/src/lib.rs", "crates/cmd/", "notes.txt", "src/", "ünï.txt"])
        .with_source(
            "def branches [] { [main 'rethink/hints'] }
             def switch [...branches: string@branches] {}
             def words [] { [{value: 'kept', append_whitespace: false} 'plain ' 'user@' 'key='] }
             def say [word: string@words] {}
             def refs [] { [main~ 'HEAD@{' 'HEAD~2'] }
             extern show [ref: string@refs]
             extern rebase [branch: string@[main topic], from?: string@[v1 v2], --onto(-o): string@[v1 v2]]",
        )
}

/// Taking an offer replaces the whole word the cursor is in, and leaves the rest of the line.
#[rstest]
#[case::at_the_end("str repl⌶", "str replace", "str replace ⌶")]
#[case::before_an_argument("str repl⌶ a b", "str replace", "str replace⌶ a b")]
#[case::inside_a_word(
    "[[size name]; [1 a]] | where si⌶ze > 1",
    "size",
    "[[size name]; [1 a]] | where size⌶ > 1"
)]
#[case::inside_a_path("ls crates/cl⌶/src", "crates/cli/", "ls crates/cli/⌶src")]
#[case::a_value_with_a_slash("switch rethink/h⌶", "rethink/hints", "switch rethink/hints ⌶")]
fn taking_an_offer_replaces_the_word_at_the_cursor(
    #[case] line: &str,
    #[case] offer: &str,
    #[case] after: &str,
) {
    assert_eq!(shell().at(line).taking(offer), after);
}

/// A space follows what is finished, and nothing follows what is gone on with: a directory, a
/// column that holds a record, a key, and a value whose completer says so or that ends in the
/// `=` or `@` its other half is typed after.
#[rstest]
#[case::a_flag("ls --al⌶", "--all", "ls --all ⌶")]
#[case::a_file("open no⌶", "notes.txt", "open notes.txt ⌶")]
#[case::a_file_with_wide_characters("open ünï⌶", "ünï.txt", "open ünï.txt ⌶")]
#[case::a_directory("open sr⌶", &dir("src"), &format!("open {}⌶", dir("src")))]
#[case::a_column("{a: {b: 1}, c: 2} | get ⌶", "c", "{a: {b: 1}, c: 2} | get c ⌶")]
#[case::a_column_that_holds_a_record(
    "{a: {b: 1}, c: 2} | get ⌶",
    "a",
    "{a: {b: 1}, c: 2} | get a⌶"
)]
#[case::a_key("[{os: linux}, {o⌶", "os: ", "[{os: linux}, {os: ⌶")]
#[case::a_value_that_says_so("say ⌶", "kept", "say kept⌶")]
#[case::a_value_that_ends_in_a_space("say ⌶", "plain", "say plain ⌶")]
#[case::a_value_before_its_host("say ⌶", "user@", "say user@⌶")]
#[case::a_value_before_what_it_is_set_to("say ⌶", "key=", "say key=⌶")]
#[case::a_value_that_counts_on("show m⌶", "main~", "show main~⌶")]
#[case::a_brace_that_is_not_over("show HEAD@⌶", "HEAD@{", "show HEAD@{⌶")]
#[case::a_quote_that_was_opened("show 'm⌶", "main~", "show main~⌶")]
#[case::a_whole_reference("show HEAD~⌶", "HEAD~2", "show HEAD~2 ⌶")]
fn a_space_follows_what_is_finished(#[case] line: &str, #[case] offer: &str, #[case] after: &str) {
    assert_eq!(shell().at(line).taking(offer), after);
}

/// A file whose name must be quoted is written in quotes of its own, in place of any that were
/// opened for it.
#[rstest]
#[case::none("play m⌶", "`my song`", "play `my song` ⌶")]
#[case::one_that_is_open("play 'm⌶", "'my song'", "play 'my song' ⌶")]
#[case::one_that_is_closed("play \"m⌶\"", "\"my song\"", "play \"my song\" ⌶")]
#[case::one_after_a_flag("play --from='m⌶", "'my song'", "play --from='my song' ⌶")]
fn a_file_is_taken_in_the_quotes_around_it(
    #[case] line: &str,
    #[case] offer: &str,
    #[case] after: &str,
) {
    let shell = Shell::new()
        .with_files(&["my song"])
        .with_source("extern play [file: path, --from: path]");
    assert_eq!(shell.at(line).taking(offer), after);
}

/// The end of a line is no space after what is finished, however a file ends its lines.
#[rstest]
fn a_space_follows_what_ends_a_line_of_a_file(#[values("\n", "\r\n")] end: &str) {
    let asked = shell().in_file(&format!("ls --al⌶{end}ls"));
    assert_eq!(asked.taking("--all"), format!("ls --all ⌶{end}ls"));
}

/// A command that takes a closure is taken with the braces of one, and the cursor in them,
/// unless a closure is already there.
#[rstest]
#[case::at_the_end("ls | ea⌶", "each", "ls | each { ⌶ }")]
#[case::before_the_rest_of_a_pipeline("ls | ea⌶ | length", "each", "ls | each { ⌶ } | length")]
#[case::before_its_closure("ls | ea⌶ { $in.name }", "each", "ls | each⌶ { $in.name }")]
#[case::a_closure_of_two("[1 2] | redu⌶", "reduce", "[1 2] | reduce {|it, acc| ⌶ }")]
fn a_command_is_taken_with_the_closure_it_takes(
    #[case] line: &str,
    #[case] offer: &str,
    #[case] after: &str,
) {
    assert_eq!(shell().at(line).taking(offer), after);
}

/// A `<word>` in the line stands for a value that is still to be given: wherever the cursor is
/// in it, the values of its place are offered, and the one that is taken replaces all of it and
/// goes on to the next.
#[test]
fn a_placeholder_is_replaced_by_the_value_it_stands_for() {
    const LINE: &str = "rebase <branch> <from> --onto <ref>";
    let shell = shell().by_prefix();
    for cursor in 7..=15 {
        let asked = shell.ask(LINE, cursor);
        asked.offers(&["main", "topic"]);
        assert_eq!(asked.taking("main"), "rebase main ⌶<from> --onto <ref>");
    }
    shell.at(LINE).offers(&["v1", "v2"]).replaces("<ref>");
}

/// A `<` that is in a quote, or has a space after it, or follows a word, begins no placeholder:
/// what is offered there replaces what is before the cursor, as anywhere.
#[rstest]
#[case::in_a_quote("rebase \"<branch>\"⌶")]
#[case::inside_a_quote("rebase \"<b⌶ranch>\"")]
#[case::with_a_space("rebase <a b⌶>")]
#[case::after_a_word("rebase x<branch>⌶")]
fn a_placeholder_is_a_word_of_its_own(#[case] line: &str) {
    let asked = shell().at(line);
    for offer in &asked.offers {
        assert_eq!(offer.span.end, asked.cursor, "`{}` replaces", offer.value);
    }
}
