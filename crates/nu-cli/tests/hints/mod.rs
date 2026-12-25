//! What [`NuHinter`] hints: a line that was run before and can be run again, the line that was
//! run here, that went well, often and lately first, read from the history no more than it
//! has to be.

use crate::completions::suite::{history::Ran, laws, shell::Shell};
use nu_cli::NuHinter;
use proptest::prelude::*;
use reedline::{Hinter, History};
use rstest::rstest;
use std::{fs, thread, time::Duration};

/// A directory with a directory, a file and an archive in it, and commands of an argument
/// that a completer gives and of one that anything is.
fn shell() -> Shell {
    Shell::new()
        .with_files(&["dir/", "file.txt", "old.zip"])
        .with_source(
            "def branches [] { [main feature] }
             def tool [--force, target: string@branches] {}
             def free [target: string] {}
             alias latest = do { tool feature }",
        )
}

/// What `hinter` hints for `line`, typed in the directory `here`, from what `ran`.
fn hint(hinter: &mut NuHinter, ran: &dyn History, line: &str, here: &str) -> String {
    hinter.handle(line, line.len(), ran, false, here)
}

/// What the shell hints for `line` once `ran` was run, in its directory.
fn hint_after(shell: &Shell, ran: &[&str], line: &str) -> String {
    let here = shell.here().to_string_lossy();
    hint(
        &mut shell.hinter(),
        &Ran::lines(ran.iter().copied()),
        line,
        &here,
    )
}

/// What was run in `dir`, each of `lines` ending well.
fn ran_in(dir: &str, lines: impl IntoIterator<Item = impl AsRef<str>>) -> Ran {
    (lines.into_iter()).fold(Ran::default(), |ran, line| {
        ran.then_ended(dir, Some(0), line.as_ref())
    })
}

/// A line whose argument a completer gives is hinted once the completer says it still gives it,
/// and an older one where it does not; an argument that anything is, at once.
#[rstest]
#[case::still_given(&["tool feature", "tool gone"], "tool ", "feature")]
#[case::begun(&["tool feature", "tool fegone"], "tool fe", "ature")]
#[case::no_longer_given(&["tool gone"], "tool ", "")]
#[case::after_a_flag(&["tool --force feature", "tool --force gone"], "tool ", "--force feature")]
#[case::of_anything(&["free anything"], "free ", "anything")]
#[case::that_an_alias_brings(&["latest"], "lat", "est")]
fn an_argument_is_hinted_while_its_completer_gives_it(
    #[case] ran: &[&str],
    #[case] line: &str,
    #[case] hinted: &str,
) {
    let shell = shell();
    let (ran, here) = (
        Ran::lines(ran.iter().copied()),
        shell.here().to_string_lossy(),
    );
    let mut hinter = shell.checking_hinter();
    // The completer answers while the line is typed: the hint is there once it has.
    let mut tries = 0..400;
    let hint = loop {
        let hint = hint(&mut hinter, &ran, line, &here);
        if !hint.is_empty() || tries.next().is_none() {
            break hint;
        }
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(hint, hinted, "{line}");
}

/// A path that is gone is not hinted, and the older line of one that is there is.
#[rstest]
#[case("cd dir", "cd gone")]
#[case("open file.txt", "open gone.txt")]
#[case("rm old.zip", "rm build/old.zip")]
#[case("rm *.zip", "rm *.rar")]
#[case("ls ~", "ls /no/such/place")]
#[case("du dir", "du gone")]
#[case("source file.txt", "source gone.nu")]
#[case("source-env file.txt", "source-env gone.nu")]
#[case("watch dir { ls }", "watch gone { ls }")]
#[case("cp file.txt new.txt", "cp gone.txt new.txt")]
#[case("mv old.zip x.zip", "mv gone.zip x.zip")]
fn a_path_that_is_gone_is_not_hinted(#[case] there: &str, #[case] gone: &str) {
    let typed = &there[..=there.find(' ').expect("a command and its argument")];
    assert_eq!(
        hint_after(&shell(), &[there, gone], typed),
        &there[typed.len()..]
    );
}

/// What is not a path that has to be there is hinted whether it is or not: what a command makes,
/// the argument of a program or of no command, and what is only known once it is run.
#[rstest]
#[case("save new.json")]
#[case("touch new.txt")]
#[case("mkdir new/deeper")]
#[case("glob *.nothing")]
#[case("cp file.txt old.zip dir/new")]
#[case("^cd gone")]
#[case("git add gone.txt")]
#[case("totally-unknown gone")]
#[case("cd $env.HOME")]
#[case("cd (pwd)")]
#[case("open $nothing")]
#[case("cd -")]
fn what_need_not_be_there_is_hinted(#[case] ran: &str) {
    let typed = &ran[..ran.find(' ').unwrap_or(ran.len())];
    assert_eq!(hint_after(&shell(), &[ran], typed), &ran[typed.len()..]);
}

/// A directory is not a file, only the first statement of a line is checked, and a line that is
/// typed whole hints nothing but what ends it.
#[rstest]
#[case::a_directory_that_is_gone(&["cd gone"], "cd ", "")]
#[case::a_file_that_is_not_a_directory(&["cd file.txt"], "cd ", "")]
#[case::an_older_directory(&["cd file.txt", "cd dir"], "cd ", "dir")]
#[case::what_the_first_statement_makes(&["mkdir out; cd out"], "mkdir", " out; cd out")]
#[case::the_first_statement_gone(&["cd gone; ls"], "cd", "")]
#[case::what_ends_a_line(&["cd dir/", "cd dir"], "cd dir", "/")]
#[case::a_line_typed_whole(&["cd dir"], "cd dir", "")]
fn what_is_checked_of_a_line(#[case] ran: &[&str], #[case] line: &str, #[case] hinted: &str) {
    assert_eq!(hint_after(&shell(), ran, line), hinted, "{line}");
}

/// Sixteen lines are checked before a hint is given up on: sixteen that are gone hide an older
/// one that is there, and fifteen do not.
#[rstest]
#[case(16, "")]
#[case(15, "file.txt")]
fn so_many_lines_are_checked(#[case] gone: usize, #[case] hinted: &str) {
    let gone = (0..gone).map(|n| format!("open gone{n}.txt"));
    let ran: Vec<_> = std::iter::once("open file.txt".to_owned())
        .chain(gone)
        .collect();
    let ran: Vec<_> = ran.iter().map(String::as_str).collect();
    assert_eq!(hint_after(&shell(), &ran, "open "), hinted);
}

/// A hint is taken whole or by its next word, and goes on from the text before the cursor.
#[test]
fn a_hint_is_taken_whole_or_by_its_next_word() {
    let shell = shell();
    let mut hinter = shell.hinter();
    let ran = Ran::lines(["open  file.txt"]);
    let hinted = hint(&mut hinter, &ran, "op", &shell.here().to_string_lossy());
    assert_eq!(hinted, "en  file.txt");
    let taken = (hinter.complete_hint(), hinter.next_hint_token());
    assert_eq!(taken, ("en  file.txt".into(), "en".into()));
    assert!(hinter.continues_text_before_cursor());
}

/// Of the lines that begin with what is typed, the one run here comes first, then one that went
/// well (or whose end nobody knows), then one run more often, then the latest.
#[rstest]
#[case::run_here(&[("old.zip", true, Some(1)), ("file.txt", false, Some(0)), ("file.txt", false, Some(0))], "old.zip")]
#[case::went_well(&[("old.zip", false, Some(0)), ("file.txt", false, Some(1))], "old.zip")]
#[case::ended_unknown(&[("old.zip", false, None), ("file.txt", false, Some(1))], "old.zip")]
#[case::more_often(&[("file.txt", false, Some(0)), ("dir", false, Some(0)), ("file.txt", false, Some(0)), ("old.zip", false, Some(0))], "file.txt")]
#[case::the_latest(&[("file.txt", false, Some(0)), ("old.zip", false, Some(0))], "old.zip")]
fn what_was_run_here_well_often_and_lately_is_hinted_first(
    #[case] ran: &[(&str, bool, Option<i64>)],
    #[case] hinted: &str,
) {
    let shell = shell();
    let here = shell.here().to_string_lossy();
    let ran = ran
        .iter()
        .fold(Ran::default(), |ran, &(file, is_here, exit)| {
            let dir = if is_here { &here } else { "/elsewhere" };
            ran.then_ended(dir, exit, &format!("open {file}"))
        });
    assert_eq!(hint(&mut shell.hinter(), &ran, "open ", &here), hinted);
}

/// A line run here is hinted over any number run elsewhere since.
#[test]
fn a_line_run_here_long_ago_is_hinted_over_many_run_elsewhere() {
    let shell = shell();
    let here = shell.here().to_string_lossy();
    let ran = Ran::default().then_ended(&here, Some(0), "open file.txt");
    let ran = (0..200).fold(ran, |ran, _| {
        ran.then_ended("/elsewhere", Some(0), "open old.zip")
    });
    assert_eq!(hint(&mut shell.hinter(), &ran, "open ", &here), "file.txt");
}

/// What is typed on from a line is hinted from what was read of the history for it; what does
/// not go on from it, or is typed in another directory, reads the history again.
#[test]
fn the_history_is_read_again_only_for_what_does_not_go_on() {
    let shell = shell();
    let here = shell.here().to_string_lossy();
    let ran = ran_in(&here, ["open file.txt", "open old.zip", "ls", "open dir"]);
    let mut hinter = shell.hinter();
    assert_eq!(hint(&mut hinter, &ran, "o", &here), "pen dir");
    let searches = ran.asked();
    for (typed, hinted) in [("open ", "dir"), ("open f", "ile.txt"), ("open x", "")] {
        assert_eq!(hint(&mut hinter, &ran, typed, &here), hinted);
    }
    assert_eq!(ran.asked(), searches);
    assert_eq!(hint(&mut hinter, &ran, "l", &here), "s");
    assert!(ran.asked() > searches);

    let there = shell.here().with_file_name("there");
    fs::create_dir(&there).expect("a directory");
    for file in ["file.txt", "old.zip"] {
        fs::write(there.join(file), file).expect("a file");
    }
    let there = there.to_string_lossy();
    let ran = ran_in(&here, ["open file.txt"]);
    let mut hinter = shell.hinter();
    assert_eq!(hint(&mut hinter, &ran, "open ", &here), "file.txt");
    let searches = ran.asked();
    assert_eq!(hint(&mut hinter, &ran, "open ", &there), "file.txt");
    assert!(ran.asked() > searches);
    let ran = ran.then_ended(&there, Some(0), "open old.zip");
    for (typed, hinted) in [("open o", ""), ("", ""), ("open o", "ld.zip")] {
        assert_eq!(hint(&mut hinter, &ran, typed, &there), hinted, "{typed}");
    }
}

/// What is hinted for a line that was typed on from a shorter one is what is hinted for the
/// line typed at once.
#[test]
fn a_line_typed_on_is_hinted_as_one_typed_at_once() {
    #[rustfmt::skip]
    const LINES: &[&str] = &[
        "cd dir", "cd dir/", "cd gone", "cd ", "open file.txt", "open old.zip", "open gone.txt", "open",
        "rm old.zip", "rm *.zip", "rm *.rar", "ls", "ls dir", "ls gone", "save a.json", "touch new", "echo dir",
        "^cd gone", "cp file.txt z", "mv gone z", "c", "o",
    ];
    let shell = shell();
    let here = shell.here().to_string_lossy();
    let cases = (
        prop::collection::vec(prop::sample::select(LINES), 0..300),
        0usize..150,
        prop::sample::select(LINES),
        (0usize..16, 0usize..16),
    );
    laws::every(512, cases, |(ran, noise, line, (one, other))| {
        let (shorter, longer) = (
            one.min(other).min(line.len()),
            one.max(other).min(line.len()),
        );
        let noise = (0..noise).map(|n| format!("cp n{n} z"));
        let ran: Vec<_> = ran
            .iter()
            .map(|line| line.to_string())
            .chain(noise)
            .collect();
        let ran = Ran::lines(ran.iter().map(String::as_str));
        let mut typing = shell.hinter();
        hint(&mut typing, &ran, &line[..shorter], &here);
        let typed_on = hint(&mut typing, &ran, &line[..longer], &here);
        let at_once = hint(&mut shell.hinter(), &ran, &line[..longer], &here);
        if typed_on != at_once {
            let (shorter, longer) = (&line[..shorter], &line[..longer]);
            return Err(format!(
                "`{shorter}` typed on to `{longer}` hints {typed_on:?}, not {at_once:?}"
            ));
        }
        Ok(())
    });
}
