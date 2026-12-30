//! The laws asked of lines nobody would write: words that mean something to the parser put
//! together at random, and lines that are known to be hard, with the cursor anywhere in them.
//!
//! Real code is what [`real_code`](super::real_code) asks about. It is written by people who
//! know the language, and has none of what a line has while it is being typed wrong.

use super::{
    laws,
    shell::{CURSOR, Shell},
};
use proptest::prelude::*;
use rstest::rstest;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Words and parts of words that the parser reads each in its own way.
#[rustfmt::skip]
const WORDS: &[&str] = &[
    "ls", "open", "cd", "str trim", "str", "where", "each", "get", "select", "sort-by", "from json", "help", "use",
    "def", "let", "mut", "const", "if", "else", "for", "in", "match", "try", "catch", "do", "print", "which", "ps",
    "date now", "std", "alias", "export", "source", "module", "overlay", "extern", "fake-cmd", "attr", "@example",
    "@complete", "|", "|", "|", ";", "=", "=>", ",", ":", "--help", "-h", "--", "-", "--raw", "-l", "-la", "--all",
    "--flag", "-f", "--unknown", "...", "$x", "$env", "$env.", "$nu.", "$", "$in", "$env.PATH", ".", "..", "./",
    "../", "~", "~/", "/", "src/", "nested dir/", "a.b", "0", "1.5", "true", "null", "1kb", "1..2", "(", ")", "{",
    "}", "[", "]", "{|x|", "{|", "(ls ", "[[a b]; [1 2]]", "{a: 1}", "r#'", "'#", "\"", "'", "`", "\"abc\"", "'abc'",
    "`abc`", "\"abc", "'abc", "`abc", "\"a b", "'it''s'", "\"a\\\"b\"", "$\"", "$\"(", "$'", "ü", "ünï", "e\u{301}",
    "e\u{301}\u{302}\u{303}", "😀", "👨\u{200d}👩\u{200d}👧", "日本語", "שלום", "\u{200b}", "\u{feff}", "İ", "ß",
    "ﬁ", "\u{0}", "\u{7f}", "#", "# c", "#!", "t", "alpha",
];

/// What is between two words, which is most often a space and sometimes nothing.
const BETWEEN: &[&str] = &[" ", " ", " ", " ", "", "", "\t", "\n", "\r\n", "  "];

/// Lines that have gone wrong before, or are where a reading of a line ends: in a comment, a
/// string, a closure, a record, a redirection, a character of several bytes.
#[rustfmt::skip]
const HARD: &[&str] = &[
    "", " ", "\t", "\n", "\r\n", "#", "# a comment", "ls # a comment ", "ls |", "ls|wh", "ls;ls", "(ls ",
    "[1 2 3] | each {|x| $x ", "[1 2 3] | each {|x| $x + ", "ls | where size ", "ls | get na", "{a: ", "{a: (ls ",
    "let x = {a: 1}; $x.", "$env.config.completions.", "\"string with $(ls ", "$\"interp ($nu.", "\"unterminated",
    "'unterminated", "`unterminated", "r#'raw string", "ls \"my dir/", "ls 'nested dir/", "ls nested\\ dir/", "ls ~/",
    "ls ../..", "ls --long=t", "ls -- -", "^ls --a", "% ls", "ls o> ", "ls e>| ", "ls | save -f ", "use std/ass",
    "use std [a", "overlay use s", "def f [x: string@co", "def f [--", "if true { ls } el",
    "match $x { {a: $y} => $", "try { ls } catch {|e| $e.m", "@example \"x\" { ", "alias f = ^ls; f ", "ls ünï",
    "ls emoji😀", "ls e\u{301}", "ls \u{200b}", "日本語 ", "ls 日本語/", "let 😀 = 1; $😀", "ls \u{0}", "1 + ",
    "1..", "'a' =~ ", "ls ...[", "ls \\", "ls \\\nl", "t ", "t a", "t -", "t --flag ", "t -f a", "fake-cmd ",
    "fake-cmd -f ", "for x in 1..3 i", "help alp", "&&", "||", "A=b ", "%\nl", "= | l", "(ls  #\n", "(ls | # c\n",
    "\"a #b\" | ", "@example # for\n", "&% ", "if  sort-by\t=> ", "$ --flag\t@complete ",
];

/// A shell with files of plain and of awkward names, and a command whose argument and flag
/// take what a completer of its own gives.
fn shell() -> Shell {
    #[rustfmt::skip]
    let files = [
        "alpha", "alphabet.txt", "beta", "gamma.nu", "delta.txt", "delta.rs", "plain.txt", "with space.txt",
        "it's.txt", "$dollar.txt", "ünï.txt", "emoji😀.txt", "nested dir/inner file.txt", "src/main.rs", "src/mod.rs",
    ];
    Shell::new().with_files(&files).with_source(
        "def fruits [] { [apple apricot banana cherry 'a b'] }
         def t [x: string@fruits, --flag (-f): string@fruits] {}
         def alpha-run [] {}
         def alpha-sun [] {}
         def 'foo bar' [] {}",
    )
}

/// The cursor is asked for in the middle of a character and past the end of the line as well:
/// an editor has asked for both.
#[test]
fn the_laws_hold_at_every_cursor_of_a_hard_line() {
    let (shell, mut offering) = (shell(), 0);
    for line in HARD {
        for cursor in 0..=line.len() + 2 {
            match laws::of_a_line(&shell, line, cursor) {
                Ok(asked) => offering += usize::from(!asked.offers.is_empty()),
                Err(broken) => panic!("{broken}"),
            }
        }
    }
    // Laws of answers that offer nothing hold of any completer, a broken one too.
    assert!(offering > 500, "{offering} cursors offered something");
}

/// The parser stops where the stack ends, and leaves a tree about as deep as the stack was.
/// Whatever then reads that tree has the same stack to read it on.
#[rstest]
fn a_line_nested_too_deep_is_painted_and_completed(
    #[values(
        "(",
        "[",
        "{",
        "{a: ",
        "{|x| ",
        "$\"(",
        "ls | each { ",
        "if true { ",
        "match 1 { 1 => ",
        "1 + (",
        "not "
    )]
    nest: &'static str,
) {
    // The stack of a prompt's thread.
    let prompt = std::thread::Builder::new().stack_size(8 * 1024 * 1024);
    let painted = prompt.spawn(move || {
        let mut session = shell().painting_session();
        let line = format!("{}ls{CURSOR}", nest.repeat(2000));
        session.paint(&line);
        session.at(&line);
    });
    painted.expect("a thread").join().expect("no panic");
}

#[test]
fn the_laws_hold_of_words_put_together_at_random() {
    let word = prop_oneof![
        8 => prop::sample::select(WORDS).prop_map(str::to_owned),
        1 => "[ -~]{1,4}",
        1 => "\\PC{1,3}",
    ];
    let line =
        prop::collection::vec((word, prop::sample::select(BETWEEN)), 0..12).prop_map(|words| {
            words
                .iter()
                .flat_map(|(word, then)| [word.as_str(), then])
                .collect::<String>()
        });
    let line_and_cursor = line.prop_flat_map(|line| {
        let end = line.len();
        (
            Just(line),
            prop_oneof![1 => Just(end), 4 => 0..=end, 1 => end..end + 4],
        )
    });
    let (shell, offering, asked) = (shell(), AtomicUsize::new(0), AtomicUsize::new(0));
    laws::every(64, line_and_cursor, |(line, cursor)| {
        let answer = laws::of_a_line(&shell, &line, cursor).map_err(|broken| broken.to_string())?;
        asked.fetch_add(1, Ordering::Relaxed);
        offering.fetch_add(usize::from(!answer.offers.is_empty()), Ordering::Relaxed);
        Ok(())
    });
    // Laws of answers that offer nothing hold of any completer, a broken one too.
    let (offering, asked) = (offering.into_inner(), asked.into_inner());
    assert!(
        offering * 4 > asked,
        "{offering} of {asked} lines offered something"
    );
}
