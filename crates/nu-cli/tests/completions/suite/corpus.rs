//! Real Nushell code to ask completion about.
//!
//! The code is the standard library and the default config files of this repository, and any
//! directory named in `NU_COMPLETION_CORPUS` (a `PATH`-like list; a checkout of `nu_scripts`,
//! say). Two things are asked of it:
//!
//! - **What was written is offered.** Wherever the code calls a command, passes a flag or reads
//!   a variable, the code is cut off part-way through that word, as if it were being typed, and
//!   the word that was written has to be among the offers ([`written`], [`Written::typed`]).
//! - **The laws hold.** The code is cut off anywhere, or damaged, and
//!   [`laws`](super::laws) are checked of the answer.
//!
//! `NU_COMPLETION_CORPUS_SITES` is how many places of each file are asked about (`all` for every
//! one); the default keeps the suite quick.

use super::shell::Shell;
use nu_parser::{FlatShape, flatten_block, parse};
use nu_protocol::{DeclId, engine::StateWorkingSet};
use std::{
    collections::HashSet,
    env, fs,
    ops::Range,
    path::{Path, PathBuf},
};

/// The directories of this repository that hold Nushell code written to be run.
const OWN_ROOTS: &[&str] = &["crates/nu-std/std", "crates/nu-config/default_files"];

/// How many places of a file are asked about unless `NU_COMPLETION_CORPUS_SITES` says.
const SITES_PER_FILE: usize = 12;

/// Every `.nu` file of the corpus with its text, in an order that does not change.
pub fn files() -> Vec<(PathBuf, String)> {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut roots: Vec<PathBuf> = OWN_ROOTS.iter().map(|root| repository.join(root)).collect();
    if let Some(more) = env::var_os("NU_COMPLETION_CORPUS") {
        roots.extend(env::split_paths(&more));
    }
    let mut found = Vec::new();
    for root in roots {
        collect(&root, &mut found);
    }
    found.sort();
    found
        .into_iter()
        .filter_map(|path| Some((fs::read_to_string(&path).ok()?, path)))
        .map(|(text, path)| (path, text))
        .collect()
}

fn collect(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            collect(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "nu") {
            found.push(path);
        }
    }
}

/// How many places of a file to ask about: `None` for all of them.
pub fn sites_per_file() -> Option<usize> {
    match env::var("NU_COMPLETION_CORPUS_SITES").ok().as_deref() {
        Some("all") => None,
        Some(count) => Some(count.parse().unwrap_or(SITES_PER_FILE)),
        None => Some(SITES_PER_FILE),
    }
}

/// `count` of `items`, spread evenly over them, or all of them.
pub fn spread<T>(items: Vec<T>, count: Option<usize>) -> Vec<T> {
    let Some(count) = count.filter(|count| *count < items.len()) else {
        return items;
    };
    let step = items.len() / count.max(1);
    items.into_iter().step_by(step.max(1)).take(count).collect()
}

/// What kind of word the code wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// The name of a command the shell has, where it is called.
    Command,
    /// A long flag of such a command.
    Flag,
    /// A variable, where it is read after the `let`, `mut` or `const` that made it.
    Variable,
}

/// A word the code wrote that completion should have been able to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub kind: Kind,
    /// Where the word is in the source.
    pub span: Range<usize>,
}

impl Written {
    /// The source up to part-way through the word, as when it was being typed: after its
    /// sigil (`--`, `$`) and the first half of its characters.
    pub fn typed<'s>(&self, source: &'s str) -> &'s str {
        let word = &source[self.span.clone()];
        let sigil = match self.kind {
            Kind::Command => 0,
            Kind::Flag => 2,
            Kind::Variable => 1,
        };
        let half = (word[sigil..].chars().count() / 2).max(1);
        let typed = word[sigil..]
            .char_indices()
            .nth(half)
            .map_or(word.len(), |(at, _)| sigil + at);
        &source[..self.span.start + typed]
    }

    /// The word as the source has it, which is what completion should offer.
    pub fn text<'s>(&self, source: &'s str) -> &'s str {
        &source[self.span.clone()]
    }
}

/// The words of `source` that completion should be able to write, in the order they come.
///
/// Only what the cut-off source still knows is kept. A command has to be one the shell has, not
/// one the file defines further down, and a variable has to be read after its declaration.
pub fn written(shell: &Shell, source: &str) -> Vec<Written> {
    let engine = shell.engine();
    let mut working_set = StateWorkingSet::new(engine);
    let start = working_set.next_span_start();
    let block = parse(&mut working_set, None, source.as_bytes(), false);
    let known = |decl_id: DeclId| decl_id.get() < engine.num_decls();

    let (mut found, mut declared, mut last_call) = (Vec::new(), HashSet::new(), None);
    for (span, shape) in flatten_block(&working_set, &block) {
        let Some(span) = span
            .start
            .checked_sub(start)
            .zip(span.end.checked_sub(start))
            .map(|(from, to)| from..to)
        else {
            continue;
        };
        let Some(word) = source.get(span.clone()) else {
            continue;
        };
        let kind = match shape {
            FlatShape::InternalCall(decl_id) if known(decl_id) => {
                last_call = Some(decl_id);
                // A name written as it is called, and not through an alias or a sigil.
                (engine.get_decl(decl_id).name() == word).then_some(Kind::Command)
            }
            FlatShape::InternalCall(_) => {
                last_call = None;
                None
            }
            FlatShape::Flag => word
                .strip_prefix("--")
                .zip(last_call)
                .filter(|(name, decl_id)| {
                    let signature = engine.get_decl(*decl_id).signature();
                    signature.named.iter().any(|flag| flag.long == *name)
                })
                .map(|_| Kind::Flag),
            FlatShape::VarDecl(var_id) => {
                declared.insert(var_id);
                None
            }
            FlatShape::Variable(var_id) if declared.contains(&var_id) => Some(Kind::Variable),
            _ => None,
        };
        if let Some(kind) = kind {
            found.push(Written { kind, span });
        }
    }
    found
}

/// A source of numbers that is the same on every run: a failure names the line that broke, and
/// the line is found again.
pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    /// A number below `bound`, which is not zero.
    pub fn below(&mut self, bound: usize) -> usize {
        // xorshift64
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound.max(1) as u64) as usize
    }
}

/// What a line is damaged with: the characters whose pairing and nesting completion has to
/// read through.
const DAMAGE: &[&str] = &[
    "\"", "'", "`", "(", ")", "{", "}", "[", "]", "|", "$", "-", "--", " ", ".", "=", ";", "\n",
    "^", "@", "#", "é", "…",
];

/// `text` with one thing wrong with it: a piece of [`DAMAGE`] put in, or a character taken out.
pub fn damaged(text: &str, dice: &mut Dice) -> String {
    let at = text.floor_char_boundary(dice.below(text.len() + 1));
    let mut damaged = text.to_owned();
    match text[at..].chars().next() {
        Some(removed) if dice.below(3) == 0 => {
            damaged.replace_range(at..at + removed.len_utf8(), "");
        }
        _ => damaged.insert_str(at, DAMAGE[dice.below(DAMAGE.len())]),
    }
    damaged
}
