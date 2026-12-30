//! A completer is kept from one question to the next, as the one of a prompt is, and what it
//! keeps does not show: of the directories, the programs, and the parse its highlighter made of
//! the line, it answers as one that was just made. Nor does what the shell keeps from one prompt
//! to the next, in another directory: it answers as a shell that was just started.

use super::{laws, shell::Shell};
use proptest::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// What is done between two questions.
#[derive(Debug, Clone)]
enum Step {
    Type(&'static str),
    Backspace,
    Clear,
    AddFile(&'static str),
    AddProgram(&'static str),
    /// The highlighter paints the line, which the completer then reads the parse of.
    Paint,
    /// The next prompt is in this directory, where there is one.
    Cd(&'static str),
}

/// What a line is begun with before anything is typed: an argument of each kind, in a pipeline
/// and in parentheses, and none.
const BEGUN: &[&str] = &[
    "",
    "t ",
    "ls ",
    "ls src/",
    "cd ",
    "open ",
    "print (t ",
    "ls | where ",
    "^",
];

/// Directories and a program, and a command whose argument a completer of its own gives.
fn shell() -> Shell {
    Shell::new()
        .with_files(&["alpha", "alphabet.txt", "beta/", "src/main.rs"])
        .with_programs(&["ztool", "zeta-run"])
        .with_source("def fruits [] { [apple apricot banana] }\ndef t [x: string@fruits] {}")
        .settled()
}

#[test]
fn a_session_answers_as_one_that_was_just_made() {
    #[rustfmt::skip]
    let step = prop_oneof![
        8 => prop::sample::select(&["a", "b", "e", "z", "t", "r", ".", "/", "-", "s", "ü", " ", "|", "(", "\"", "$", "😀"][..])
            .prop_map(Step::Type),
        3 => Just(Step::Backspace),
        1 => Just(Step::Clear),
        1 => prop::sample::select(&["alpine.txt", "betamax", "src/new.rs", "zeta.txt", "zoo/inner"][..])
            .prop_map(Step::AddFile),
        1 => prop::sample::select(&["zeta-new", "zz-top", "alp-exec"][..]).prop_map(Step::AddProgram),
        2 => Just(Step::Paint),
        1 => prop::sample::select(&["beta", "src", ".."][..]).prop_map(Step::Cd),
    ];
    let cases = (
        prop::sample::select(BEGUN),
        prop::collection::vec(step, 1..24),
        any::<bool>(),
    );
    let (compared, offering) = (AtomicUsize::new(0), AtomicUsize::new(0));
    laws::every(24, cases, |(begun, steps, painting)| {
        let mut shell = shell();
        let session_of = |shell: &Shell| {
            if painting {
                shell.painting_session()
            } else {
                shell.session()
            }
        };
        let mut session = session_of(&shell);
        let mut typed = String::new();
        for step in steps {
            match step {
                Step::Type(text) => typed.push_str(text),
                Step::Backspace => drop(typed.pop()),
                Step::Clear => typed.clear(),
                Step::AddFile(file) => drop(shell.write(file, "")),
                Step::AddProgram(name) => shell.install(name, ""),
                Step::Paint => session.paint(&format!("{begun}{typed}")),
                Step::Cd(dir) => {
                    if let Some(there) = shell.in_dir(dir) {
                        shell = there;
                        session = session_of(&shell);
                    }
                }
            }
            let line = format!("{begun}{typed}");
            let (kept, new) = (session.at(&line), shell.forgetting().at(&line));
            if kept.offers != new.offers {
                return Err(format!(
                    "`{}` after {step:?}: a kept session offers {:?}, a new shell {:?}",
                    new.shown(),
                    kept.values(),
                    new.values()
                ));
            }
            compared.fetch_add(1, Ordering::Relaxed);
            offering.fetch_add(usize::from(!new.offers.is_empty()), Ordering::Relaxed);
        }
        Ok(())
    });
    // Answers that offer nothing agree whatever is kept.
    let (offering, compared) = (offering.into_inner(), compared.into_inner());
    assert!(
        offering * 2 > compared,
        "{offering} of {compared} answers offered something"
    );
}
