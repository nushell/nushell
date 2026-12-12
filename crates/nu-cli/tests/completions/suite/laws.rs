//! What holds of every answer, whatever the line and wherever the cursor.
//!
//! The tests that name a line and what it offers say what completion does. These say what it
//! never does, so they can be asked of lines nobody wrote a test for: the lines of real Nushell
//! code in [`corpus`](super::corpus), cut off anywhere and damaged at random.

use super::shell::{Asked, Offer, Shell};
use proptest::{
    strategy::Strategy,
    test_runner::{Config, TestCaseError, TestRng, TestRunner},
};
use std::{collections::HashSet, fmt};

/// A law an answer broke, with the line and the offer that broke it.
#[derive(Debug)]
pub struct Broken {
    pub law: &'static str,
    pub line: String,
    pub detail: String,
}

impl fmt::Display for Broken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The cursor of a cut-off file is at its end, and the end is what there is to see.
        let from = self
            .line
            .ceil_char_boundary(self.line.len().saturating_sub(200));
        write!(
            f,
            "{}: {}\n  at `…{}`",
            self.law,
            self.detail,
            &self.line[from..]
        )
    }
}

/// The laws of one answer by itself.
///
/// - **an offer replaces text that is there**: its span is in the line, on characters, and
///   does not start after the cursor, since what it replaces is what was typed.
/// - **an offer is made once**: no two offers put the same value over the same span.
pub fn of_an_answer(asked: &Asked) -> Result<(), Broken> {
    let broken = |law, detail: String| Broken {
        law,
        line: asked.shown(),
        detail,
    };
    let mut made = HashSet::new();
    for offer in &asked.offers {
        let Offer { value, span, .. } = offer;
        let fault = if span.start > span.end {
            Some("its span ends before it starts")
        } else if span.end > asked.line.len() {
            Some("its span ends after the line")
        } else if !asked.line.is_char_boundary(span.start) || !asked.line.is_char_boundary(span.end)
        {
            Some("its span cuts a character")
        } else if span.start > asked.cursor {
            Some("its span starts after the cursor")
        } else {
            None
        };
        if let Some(fault) = fault {
            return Err(broken(
                "an offer replaces text that is there",
                format!("`{value}` over {span:?}: {fault}"),
            ));
        }
        if !made.insert((value.as_str(), span.clone())) {
            return Err(broken(
                "an offer is made once",
                format!("`{value}` over {span:?} is offered twice"),
            ));
        }
    }
    Ok(())
}

/// The laws of an answer and of what the shell answers next.
///
/// Beside [`of_an_answer`]:
/// - **the same question has the same answer**: asked again, the line offers the same values
///   in the same order.
/// - **typing towards an offer keeps it**: an offer that begins with what was typed is still
///   offered once one more of its characters is typed. Checked for the best few offers that are
///   plain words, where the next character can only mean the word.
/// - **typing more offers no more**: what is offered for the word once that character is typed
///   was offered before it. A list that grows as a word is typed out moves what the eye was on.
///   What replaces the words before it as well is a correction of the line (`st t` for
///   `str trim`), and is offered once the line can be read as it.
pub fn of_a_line(shell: &Shell, line: &str, cursor: usize) -> Result<Asked, Broken> {
    let asked = shell.ask(line, cursor);
    of_an_answer(&asked)?;

    let again = shell.ask(line, cursor);
    if again.values() != asked.values() {
        return Err(Broken {
            law: "the same question has the same answer",
            line: asked.shown(),
            detail: format!("first {:?}, then {:?}", asked.values(), again.values()),
        });
    }

    let towards = |offer| Some((offer, next_character_towards(&asked, offer)?));
    for (offer, next) in asked.offers.iter().filter_map(towards).take(KEPT_OFFERS) {
        let mut typed = asked.line.clone();
        typed.insert(asked.cursor, next);
        let narrowed = shell.ask(&typed, asked.cursor + next.len_utf8());
        of_an_answer(&narrowed)?;
        let before = asked.values();
        let for_the_word = |new: &&Offer| new.span.start == offer.span.start;
        let mut new: Vec<_> = narrowed
            .offers
            .iter()
            .filter(for_the_word)
            .map(|new| &new.value)
            .collect();
        new.retain(|value| !before.contains(&value.as_str()));
        if !new.is_empty() {
            return Err(Broken {
                law: "typing more offers no more",
                line: narrowed.shown(),
                detail: format!("{new:?} were not offered before `{next}` was typed"),
            });
        }
        if !narrowed.values().contains(&offer.value.as_str()) {
            return Err(Broken {
                law: "typing towards an offer keeps it",
                line: narrowed.shown(),
                detail: format!(
                    "`{}` was offered before `{next}` was typed; now {:?}",
                    offer.value,
                    narrowed.values()
                ),
            });
        }
    }
    Ok(asked)
}

/// How many of the best offers that are plain words are typed towards.
const KEPT_OFFERS: usize = 3;

/// The character that types one more of `offer`, when the offer is a plain word that begins
/// with what is typed of it and the cursor is at the end of what it replaces. A word goes on
/// against the cursor only where what follows it ends a word: typed against another word, a
/// character joins the two.
fn next_character_towards(asked: &Asked, offer: &Offer) -> Option<char> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let ends_a_word = |c: char| c.is_whitespace() || ")]};|,".contains(c);
    let after = asked.line[asked.cursor..].chars().next();
    if offer.span.end != asked.cursor
        || !offer.value.chars().all(plain)
        || !after.is_none_or(ends_a_word)
    {
        return None;
    }
    let typed = &asked.line[offer.span.start..asked.cursor];
    offer.value.strip_prefix(typed)?.chars().next()
}

/// Checks `law` of `cases` inputs drawn from `strategy`, and panics with the smallest input
/// that breaks it.
///
/// The inputs are the same from one run to the next, so a test passes or fails as the code
/// does. `PROPTEST_CASES` asks for that many inputs drawn anew each time, which is fuzzing.
#[track_caller]
pub fn every<S: Strategy>(cases: u32, strategy: S, law: impl Fn(S::Value) -> Result<(), String>) {
    let asked = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse().ok());
    let config = Config {
        cases: asked.unwrap_or(cases),
        failure_persistence: None,
        ..Config::default()
    };
    let mut runner = match asked {
        Some(_) => TestRunner::new(config),
        None => {
            let rng = TestRng::deterministic_rng(config.rng_algorithm);
            TestRunner::new_with_rng(config, rng)
        }
    };
    runner
        .run(&strategy, |input| law(input).map_err(TestCaseError::fail))
        .unwrap_or_else(|broken| panic!("{broken}"));
}

/// An answer that breaks a law of one answer is caught.
#[test]
fn an_answer_that_breaks_a_law_is_caught() {
    let answer = |offers: &[(&str, std::ops::Range<usize>)]| Asked {
        line: "ls al".into(),
        cursor: 5,
        offers: (offers.iter())
            .map(|(value, span)| Offer {
                value: value.to_string(),
                shown: value.to_string(),
                description: None,
                span: span.clone(),
                taken: String::new(),
            })
            .collect(),
        message: None,
    };
    let law = |offers| of_an_answer(&answer(offers)).err().map(|broken| broken.law);
    assert_eq!(law(&[("alpha", 3..5)]), None);
    assert_eq!(
        law(&[("alpha", 6..6)]),
        Some("an offer replaces text that is there")
    );
    assert_eq!(
        law(&[("alpha", 3..9)]),
        Some("an offer replaces text that is there")
    );
    assert_eq!(
        law(&[("alpha", 3..5), ("alpha", 3..5)]),
        Some("an offer is made once")
    );
}

/// A completer that breaks a law of a line is caught: one that answers at random, one that
/// drops what it offered once a letter of it is typed, and one that offers more then.
#[test]
fn a_line_that_breaks_a_law_is_caught() {
    let shell = |answer: &str| {
        Shell::new().by_prefix().with_source(&format!(
            "def answer [line: string] {{ {answer} }}\ndef t [word: string@answer] {{}}"
        ))
    };
    let law = |answer: &str| {
        let line = "t ";
        of_a_line(&shell(answer), line, line.len())
            .err()
            .map(|broken| broken.law)
    };
    assert_eq!(law("[apple]"), None);
    assert_eq!(
        law("[(random chars)]"),
        Some("the same question has the same answer")
    );
    let typed = "$line | str ends-with ' '";
    assert_eq!(
        law(&format!("if ({typed}) {{ [apple] }} else {{ [] }}")),
        Some("typing towards an offer keeps it")
    );
    assert_eq!(
        law(&format!(
            "if ({typed}) {{ [apple] }} else {{ [apple ant] }}"
        )),
        Some("typing more offers no more")
    );
}
