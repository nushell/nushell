//! A file an editor has open. What is offered at its cursor is what a prompt offers for the
//! same words, with the rest of the file after them.

use super::shell::{Asked, Shell, program};
use rstest::rstest;

fn shell() -> Shell {
    Shell::new()
        .with_wrappers()
        .with_files(&["hello"])
        .with_programs(&["sleep", "fake-cmd"])
        .with_source("def confiding [] {}")
        .by_prefix()
}

/// Who asks: a prompt for its line, or an editor for a file.
#[derive(Debug, Clone, Copy)]
enum Asks {
    Prompt,
    Editor,
}

impl Asks {
    fn at(self, shell: &Shell, text: &str) -> Asked {
        match self {
            Self::Prompt => shell.at(text),
            Self::Editor => shell.in_file(text),
        }
    }

    fn ask(self, shell: &Shell, text: &str, cursor: usize) -> Asked {
        match self {
            Self::Prompt => shell.ask(text, cursor),
            Self::Editor => shell.ask_in_file(text, cursor),
        }
    }
}

/// The name of a command is matched by what is typed of it, which is before the cursor, and
/// replaces the whole word: what follows the word is left where it is.
#[rstest]
#[case::a_command("str repl⌶ac one", &["str replace"], "str replac")]
#[case::a_command_with_another_end("str repl⌶ZZ one", &["str replace"], "str replZZ")]
#[case::a_command_that_ends_the_text("str repl⌶ZZ", &["str replace"], "str replZZ")]
#[case::a_program("^sl⌶ZZ one", &[&*program("sleep")], "slZZ")]
#[case::a_program_that_ends_the_text("^sl⌶ZZ", &[&*program("sleep")], "slZZ")]
#[case::a_program_after_a_wrapper("sudo fake-c⌶ZZ one", &[&*program("fake-cmd")], "fake-cZZ")]
#[case::a_program_after_another_wrapper("doas fake-c⌶ZZ", &[&*program("fake-cmd")], "fake-cZZ")]
#[case::a_program_there_is_none_of("^zzz⌶ one", &[], "")]
fn a_command_replaces_the_word_the_cursor_is_in(
    #[values(Asks::Prompt, Asks::Editor)] asks: Asks,
    #[case] text: &str,
    #[case] offers: &[&str],
    #[case] word: &str,
) {
    asks.at(&shell(), text).offers(offers).replaces(word);
}

/// After `%` only the commands that are built in are named, and a command that is defined is
/// not, though it begins the same.
#[rstest]
fn a_built_in_command_is_named_after_its_sigil(#[values(Asks::Prompt, Asks::Editor)] asks: Asks) {
    asks.at(&shell(), "%confi⌶ZZ one")
        .includes(&["config", "config nu"])
        .excludes(&["confiding"])
        .replaces("confiZZ");
}

/// A cursor where a word begins is before the word, which is no part of what is completed:
/// nothing is typed of what is asked for, and what is taken leaves the word where it is.
#[rstest]
fn a_word_the_cursor_is_before_is_left_where_it_is(
    #[values(Asks::Prompt, Asks::Editor)] asks: Asks,
    #[values("⌶", "print hi; ⌶", "\n⌶", "do { ⌶ }", "(⌶)", "ls |⌶")] around: &str,
    #[values("", "ls one", "^sle one", "%ls one", "^")] word: &str,
) {
    let text = around.replacen('⌶', &format!("⌶{word}"), 1);
    asks.at(&shell(), &text)
        .includes(&["print", "confiding"])
        .replaces("");
}

/// So is an argument the cursor is before, and a member of a path is not: the path is a word
/// the cursor is in.
#[rstest]
#[case::an_argument("ls ⌶hello", &["hello"], "")]
#[case::a_member("{size: 1, name: a}.⌶size.x", &["name", "size"], "size")]
#[case::a_part_of_a_path("ls ./⌶hello", &["./hello"], "./hello")]
fn a_part_of_a_word_is_replaced_and_a_word_is_not(
    #[values(Asks::Prompt, Asks::Editor)] asks: Asks,
    #[case] text: &str,
    #[case] offers: &[&str],
    #[case] replaced: &str,
) {
    asks.at(&shell(), text).offers(offers).replaces(replaced);
}

/// A cursor in a character is read as before the character, and one past the end of the text
/// as at its end.
#[rstest]
fn a_cursor_is_read_as_the_start_of_a_character(#[values(Asks::Prompt, Asks::Editor)] asks: Asks) {
    let shell = shell();
    let inside = "ls hé".len() - 1;
    asks.ask(&shell, "ls hé", inside)
        .offers(&["hello"])
        .replaces("hé");
    asks.ask(&shell, "ls h", usize::MAX)
        .offers(&["hello"])
        .replaces("h");
}

/// A file calls a command above where it defines it, which a prompt has not read: the editor
/// is offered what the whole file defines.
#[test]
fn a_file_defines_below_the_cursor_what_is_offered_at_it() {
    let file = "def main [] { late-⌶ }\ndef late-one [--loud] {}\ndef late-two [] {}";
    let shell = shell();
    shell.in_file(file).offers(&["late-one", "late-two"]);
    shell.at(file).offers_nothing();
    shell
        .in_file("late-one --⌶\ndef late-one [--loud] {}")
        .includes(&["--loud"]);
}

/// A variable is not known above where it is made, in a file as at a prompt.
#[test]
fn a_file_makes_a_variable_where_it_says() {
    shell()
        .in_file("let early = 1\ndef main [inner: int] { $⌶ }\nlet later = 2\nconst LATE = 3")
        .includes(&["$early", "$inner"])
        .excludes(&["$later", "$LATE"]);
}

/// A word in angle brackets stands for a value in the line of a prompt, where any value takes
/// its place. In a file it is a word as any other, which what is offered begins with.
#[test]
fn a_word_in_angle_brackets_is_a_word_of_a_file() {
    let shell = shell().with_source(
        "def names [] { ['<all>' other] }
         def pick [name: string@names] {}",
    );
    let line = "pick <a⌶ll> x";
    shell.at(line).offers(&["<all>", "other"]).replaces("<all>");
    shell.in_file(line).offers(&["<all>"]).replaces("<all>");
}
