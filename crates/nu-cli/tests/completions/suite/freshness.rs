//! How long what a source gave is kept: as its `@refresh` says, and when nothing says, until a
//! file it read has changed.
//!
//! No test here waits for rows to be past their time, only for what was written to be old enough
//! that a change to it shows ([`Shell::settled`]). A source that is to take long waits for a file the test
//! writes, and rows that are to be past their time are kept for a nanosecond. That a source is
//! stopped once the prompt has left its line is told of a program, whose end can be seen: see
//! `programs`.

use super::shell::Shell;
use nu_utils::time::Instant;
use rstest::rstest;
use std::{fs, thread, time::Duration};

/// A shell where `tool` takes what the source `vers` gives, which is `body` declared after
/// `refresh`. The file `ver` says `v1`.
fn shell(refresh: &str, body: &str) -> Shell {
    let shell = Shell::new().by_prefix().with_source(&format!(
        "{refresh}
         def vers [] {{ {body} }}
         extern tool [version: string@vers]"
    ));
    shell.write("ver", "v1");
    shell.settled()
}

/// A [`shell`] whose source gives the lines of `ver`, and adds a line to `runs` each time it
/// is run. It is one that says when it is run again: what writes a file is not kept for long
/// when nothing says.
fn counted(refresh: &str) -> Shell {
    shell(refresh, r#""x\n" | save --append runs; open ver | lines"#)
}

/// How many times the source of a [`counted`] shell ran.
fn runs(shell: &Shell) -> usize {
    fs::read_to_string(shell.here().join("runs")).map_or(0, |runs| runs.lines().count())
}

/// Has `ver` say `v2` and puts the file `new` beside it. What a file says is longer than it
/// was: a file that is written twice in one tick of the clock is seen to change by its size.
fn change(shell: &Shell) {
    shell.write("ver", "v2\n");
    shell.write("new", "");
}

/// What is kept of the source `vers`, as `debug complete` tells it: how fresh it is, when
/// it is read again, and the files that are watched for it, each as the shell's directory has
/// it.
fn kept(shell: &Shell) -> String {
    let kept = shell.eval(
        "debug complete x | get kept | where source starts-with vers
         | each { $'($in.freshness) ($in.refresh) ($in.watched | str join ,)' }
         | str join ';' | str trim",
    );
    kept.replace(&*shell.here().join("").to_string_lossy(), "")
}

/// Who asks: a script, which waits for what is being read, or a prompt, which shows the first
/// answer that offers something.
#[derive(Debug, Clone, Copy)]
enum Asks {
    Script,
    Prompt,
}

impl Asks {
    fn tool(self, shell: &Shell) -> Vec<String> {
        match self {
            Self::Script => {
                let asked = shell.at("tool ⌶");
                asked.values().into_iter().map(str::to_owned).collect()
            }
            Self::Prompt => shell.session().shows("tool ⌶", || true),
        }
    }
}

/// Asks until `done`, and fails when it is not within ten seconds: for what a run that is not
/// waited for is to do.
#[track_caller]
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let asked = Instant::now();
    while !done() {
        assert!(asked.elapsed() < Duration::from_secs(10), "never {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// A source is run as often as it says, whoever asks: a prompt waits for a source it has
/// nothing of as a script does.
#[rstest]
#[case::once("@refresh once", 1)]
#[case::for_a_time("@refresh 1hr", 1)]
#[case::while_a_file_is_as_it_was("@refresh --watch [marker]", 1)]
#[case::each_time("@refresh live", 2)]
fn a_source_is_run_as_often_as_it_says(
    #[case] refresh: &str,
    #[case] ran: usize,
    #[values(Asks::Script, Asks::Prompt)] asks: Asks,
) {
    let shell = counted(refresh);
    for _ in 0..2 {
        assert_eq!(asks.tool(&shell), ["v1"]);
    }
    assert_eq!(runs(&shell), ran);
}

/// A shell that is set to keep nothing runs a source each time, whatever the source says.
#[test]
fn a_shell_that_keeps_nothing_runs_a_source_each_time() {
    let shell = counted("@refresh once").with_source("$env.config.completions.cache.answers = 0");
    for _ in 0..2 {
        shell.at("tool ⌶").offers(&["v1"]);
    }
    assert_eq!(runs(&shell), 2);
}

/// A time or the files a source names say how long its rows are good at most: a file its run read
/// that changes has it run again sooner. `once` keeps them whatever changes.
#[rstest]
#[case::once("@refresh once", 1)]
#[case::for_a_time("@refresh 1hr", 2)]
#[case::named("@refresh --watch [marker]", 2)]
fn a_source_that_says_when_is_run_again_for_a_file_it_read(
    #[case] refresh: &str,
    #[case] ran: usize,
) {
    let shell = counted(refresh);
    shell.at("tool ⌶").offers(&["v1"]);
    change(&shell);
    let again = if ran == 1 { "v1" } else { "v2" };
    until("offered what was read again", || {
        Asks::Script.tool(&shell) == [again]
    });
    assert_eq!(runs(&shell), ran);
}

/// A file a source names is watched, with a time or without one, and the source is run again
/// by the first question after the file changed: the rows it gave before are not offered.
#[rstest]
fn a_source_is_run_again_when_a_file_it_names_changed(
    #[values(
        "@refresh --watch [marker]",
        "@refresh once --watch [marker]",
        "@refresh 1hr --watch [marker other]"
    )]
    refresh: &str,
) {
    let shell = counted(refresh);
    shell.at("tool ⌶").offers(&["v1"]);
    change(&shell);
    shell.write("marker", "");
    shell.at("tool ⌶").offers(&["v2"]);
    assert_eq!(runs(&shell), 2);
}

/// A source that says nothing is kept until a file it read changes: one it opened, a
/// directory it listed, or what its pattern matched.
#[rstest]
#[case::a_file_it_opened("open ver | lines", &["v1"], &["v2"])]
#[case::a_directory_it_listed("ls | get name", &["ver"], &["new", "ver"])]
#[case::what_its_pattern_matched("glob * | path basename", &["ver"], &["new", "ver"])]
fn a_source_that_says_nothing_is_run_again_when_a_file_it_read_changed(
    #[case] body: &str,
    #[case] before: &[&str],
    #[case] after: &[&str],
) {
    let shell = shell("", body);
    shell.at("tool ⌶").offers(before);
    assert!(kept(&shell).starts_with("fresh once "), "{}", kept(&shell));
    change(&shell);
    shell.at("tool ⌶").offers(after);
}

/// A file that a pattern would match is one a source reads: it is run again once there is one.
#[rstest]
#[case::opened("open v* | lines", "vex", &["v1"], &["v1", "v2"])]
#[case::listed("ls v* | get name", "vex", &["ver"], &["ver", "vex"])]
#[case::found("glob '{ver,vex}' | path basename", "vex", &["ver"], &["ver", "vex"])]
#[case::found_below("glob '{one,two}/v*' | path basename", "two/vex", &[], &["vex"])]
fn a_source_is_run_again_when_there_is_another_file_its_pattern_matches(
    #[case] body: &str,
    #[case] another: &str,
    #[case] before: &[&str],
    #[case] after: &[&str],
) {
    let shell = shell("", body);
    shell.at("tool ⌶").offers(before);
    shell.write(another, "\nv2");
    shell.at("tool ⌶").offers(after);
}

/// What a source gave is offered to who waited for it, though the file it read was written just
/// before: too short a time for a change to show, so that the rows are not kept.
#[rstest]
fn rows_of_a_file_just_written_are_offered(#[values(Asks::Script, Asks::Prompt)] asks: Asks) {
    let shell = shell("", "open ver | lines");
    for version in ["v2", "v3"] {
        shell.write("ver", version);
        assert_eq!(asks.tool(&shell), [version]);
    }
}

/// A source that failed is run again before long, whatever it says of the rows it gives: it
/// gave none.
#[test]
fn a_source_that_failed_is_run_again_before_long() {
    let shell = shell("@refresh once", "open nothing.txt | lines");
    shell.at("tool ⌶").offers_nothing();
    assert_eq!(kept(&shell), "fresh 2s");
}

/// A file a source wanted and did not find is one it read: the source is run again by the
/// first question after the file is there.
#[test]
fn a_source_that_failed_is_run_again_when_the_file_it_wanted_is_there() {
    let shell = shell("", "open list.txt | lines");
    shell.at("tool ⌶").offers_nothing();
    assert_eq!(kept(&shell), "fresh 2s list.txt");
    shell.write("list.txt", "v1");
    shell.at("tool ⌶").offers(&["v1"]);
}

/// What nothing says is told from what the source does. Rows are kept for two seconds when a
/// change cannot be seen: the source runs a program, or reads more files than are watched.
/// What the source says stands where it says something.
#[cfg(unix)]
#[rstest]
#[case::a_file_is_read("", "open ver | lines", "fresh once ver")]
#[case::a_program_is_run("", "^say | lines", "fresh 2s")]
#[case::a_path_is_expanded("", "'v1' | path expand | path basename | lines", "fresh 2s")]
#[case::a_program_is_run_and_a_file_read("", "open ver | ^say | lines", "fresh 2s ver")]
#[case::too_many_files_are_read("", "0..70 | each { open $'f($in)' }", "fresh 2s")]
#[case::too_many_files_are_read_once(
    "@refresh once",
    "0..70 | each { open $'f($in)' }",
    "fresh once"
)]
#[case::a_file_is_read_for_a_time("@refresh 1hr", "open ver | lines", "fresh 3600s ver")]
#[case::too_many_files_are_read_for_a_time(
    "@refresh 1hr",
    "0..70 | each { open $'f($in)' }",
    "fresh 2s"
)]
#[case::a_file_is_named(
    "@refresh --watch [marker]",
    "open ver | lines",
    "fresh --watch [marker] ver,marker"
)]
fn what_is_kept_says_when_it_is_read_again(
    #[case] refresh: &str,
    #[case] body: &str,
    #[case] is_kept: &str,
) {
    let shell = shell(refresh, body).with_script("say", "echo v1");
    for file in 0..=70 {
        shell.write(&format!("f{file}"), "v1");
    }
    shell.at("tool ⌶").offers(&["v1"]);
    assert_eq!(kept(&shell), is_kept);
}

/// Rows that are past their time are shown while the source is run again, and those it gives
/// are shown once it has: a prompt does not wait for what it has an answer to.
#[test]
fn rows_past_their_time_are_shown_while_they_are_read_again() {
    let shell = shell(
        "@refresh 1ns",
        "while not ('go' | path exists) { sleep 1ms }; open ver | lines",
    );
    let go = shell.write("go", "");
    // A script is answered once the source has run for it, though what it gave is past its
    // time by then: it is not run for the same question again.
    assert_eq!(Asks::Script.tool(&shell), ["v1"]);

    fs::remove_file(&go).expect("the file was written");
    change(&shell);
    assert_eq!(Asks::Prompt.tool(&shell), ["v1"]);
    assert_eq!(kept(&shell), "refreshing 1ns ver");

    shell.write("go", "");
    until("showed what was read again", || {
        Asks::Prompt.tool(&shell) == ["v2"]
    });
}

/// A source that gives rows without end is read as far as rows are kept, and no further.
#[test]
fn a_source_without_end_is_read_to_a_bound() {
    shell("", "1.. | each { $'v($in)' }")
        .at("tool v10⌶")
        .includes(&["v10", "v100", "v1000"]);
}

/// A command that `completions.cache.live` names has its sources run each time, and another that
/// reads the same source keeps what it gave: neither is answered with what was run for the other.
/// The command is the one the line calls, whatever its words in quotes say.
#[test]
fn a_live_command_has_its_sources_run_each_time() {
    let shell = counted("@refresh once").with_source(
        "extern volatile [...versions: string@vers]
         extern steady [...versions: string@vers]
         $env.config.completions.cache.live = [volatile]",
    );
    for (line, ran) in [
        ("volatile ⌶", 1),
        ("steady ⌶", 2),
        ("volatile ⌶", 3),
        ("steady ⌶", 3),
        ("volatile 'a;b' ⌶", 4),
        ("steady 'a;volatile ' ⌶", 4),
    ] {
        shell.at(line).offers(&["v1"]);
        assert_eq!(runs(&shell), ran, "{line}");
    }
}

/// What a source is told is what its rows are kept by: an argument that is code is told as it
/// is written, so that another of the same length is another question.
#[test]
fn a_source_is_kept_by_what_it_is_told() {
    let shell = Shell::new().by_prefix().with_source(
        "def choices [place: record] {
             [($place.arguments.src | str replace '$' '')] | wrap value
         }
         extern pair [src: string, dst: string@choices.value]
         let x = 1; let y = 2",
    );
    shell.at("pair $x ⌶").offers(&["x"]);
    shell.at("pair $y ⌶").offers(&["y"]);
}
