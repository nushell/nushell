//! Completion asked about real Nushell code: see [`corpus`].

use super::{
    corpus::{self, Dice, Kind},
    laws::{self, Broken},
    shell::Shell,
};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
};

/// Of the words real code wrote, the share completion has to offer once half of the word is
/// typed. Each is just under what the corpus of this repository gives, so that a change that
/// loses offers fails here; raise them when completion gets better.
const FLOORS: [(Kind, f64); 3] = [
    (Kind::Command, 0.995),
    (Kind::Flag, 0.995),
    (Kind::Variable, 0.995),
];

/// How many of the words that were not offered a failure lists.
const LISTED: usize = 40;

/// How much of the end of the code is damaged, in bytes: damage far from the cursor is the
/// parser's to survive, not completion's.
const DAMAGED_TAIL: usize = 160;

fn shell() -> Shell {
    Shell::new().with_std()
}

/// Where a byte of a file is, for a failure to name.
fn place(path: &Path, source: &str, at: usize) -> String {
    let line = source[..at].matches('\n').count() + 1;
    format!("{}:{line}", path.display())
}

/// Checks the laws of `text` with the cursor at `cursor`. A panic is a broken law too, and is
/// reported with the text that caused it instead of ending the run.
fn check(shell: &Shell, text: &str, cursor: usize) -> Result<(), String> {
    match catch_unwind(AssertUnwindSafe(|| laws::of_a_line(shell, text, cursor))) {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(Broken { law, line, detail })) => Err(format!("{law}: {detail}\n{}", tail(&line))),
        Err(_) => Err(format!("completion panicked\n{}", tail(text))),
    }
}

/// The end of `text`, which is where the cursor of a cut-off file is.
fn tail(text: &str) -> String {
    let from = text.ceil_char_boundary(text.len().saturating_sub(DAMAGED_TAIL));
    format!("    …{}", text[from..].replace('\n', "\n    "))
}

#[test]
fn what_real_code_wrote_is_offered() {
    let shell = shell();
    let mut tally: BTreeMap<Kind, (usize, usize)> = BTreeMap::new();
    let mut missed = String::new();
    for (path, source) in corpus::files() {
        let words = corpus::spread(corpus::written(&shell, &source), corpus::sites_per_file());
        for word in words {
            let typed = word.typed(&source);
            let asked = shell.ask(typed, typed.len());
            if let Err(broken) = laws::of_an_answer(&asked) {
                panic!("{}: {broken}", place(&path, &source, word.span.start));
            }
            let offered = asked
                .offers
                .iter()
                .any(|offer| offer.value == word.text(&source));
            let (hits, all) = tally.entry(word.kind).or_default();
            *all += 1;
            if offered {
                *hits += 1;
            } else if missed.lines().count() < LISTED {
                let _ = writeln!(
                    missed,
                    "  {} {:?} `{}` after `{}`",
                    place(&path, &source, word.span.start),
                    word.kind,
                    &source[word.span.clone()],
                    typed.lines().last().unwrap_or_default().trim_start(),
                );
            }
        }
    }

    let mut report = String::new();
    let mut below = Vec::new();
    for (kind, floor) in FLOORS {
        let (hits, all) = tally.get(&kind).copied().unwrap_or_default();
        assert!(all > 0, "the corpus wrote no {kind:?}");
        let share = hits as f64 / all as f64;
        let _ = writeln!(report, "  {kind:?}: {hits} of {all} offered ({share:.3})");
        if share < floor {
            below.push(format!("{kind:?} is below {floor}"));
        }
    }
    // Shown with `--nocapture`, for a run over a corpus that has no floors to hold.
    println!("what real code wrote:\n{report}not offered:\n{missed}");
    assert!(below.is_empty(), "{below:?}");
}

#[test]
fn the_laws_hold_wherever_real_code_is_cut_off() {
    let shell = shell();
    let mut broken = Vec::new();
    for (seed, (path, source)) in corpus::files().into_iter().enumerate() {
        let mut dice = Dice::new(seed as u64);
        for _ in 0..corpus::sites_per_file().unwrap_or(source.len() / 40) {
            let cut = source.floor_char_boundary(dice.below(source.len() + 1));
            if let Err(why) = check(&shell, &source[..cut], cut) {
                broken.push(format!("{}: {why}", place(&path, &source, cut)));
            }
        }
    }
    assert!(broken.is_empty(), "{}", broken.join("\n\n"));
}

#[test]
fn the_laws_hold_in_real_code_that_is_damaged() {
    let shell = shell();
    let mut broken = Vec::new();
    for (seed, (path, source)) in corpus::files().into_iter().enumerate() {
        let mut dice = Dice::new(1000 + seed as u64);
        for _ in 0..corpus::sites_per_file().unwrap_or(source.len() / 40) {
            let cut = source.floor_char_boundary(dice.below(source.len() + 1));
            let from = source.ceil_char_boundary(cut.saturating_sub(DAMAGED_TAIL));
            let text = format!(
                "{}{}",
                &source[..from],
                corpus::damaged(&source[from..cut], &mut dice)
            );
            // The cursor is anywhere in what was damaged, and is not always at its end.
            let cursor = from + dice.below(text.len() - from + 1);
            if let Err(why) = check(&shell, &text, cursor) {
                broken.push(format!("{}: {why}", place(&path, &source, cut)));
            }
        }
    }
    assert!(broken.is_empty(), "{}", broken.join("\n\n"));
}
