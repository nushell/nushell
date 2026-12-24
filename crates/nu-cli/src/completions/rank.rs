//! The default fuzzy ranking: a match, scored by terms that can be read one by one.
//!
//! A candidate that matches the typed text gets a [`Score`] whose fields say why it ranks where
//! it does: nucleo's alignment score, a bonus for a prefix, for an exact name, for a match in a
//! path's file name, a penalty for a dotfile the user did not ask for, and three inputs that a
//! caller supplies (how often the candidate was used, its git status, whether a command takes
//! what is piped into it). The terms are summed by [`Score::total`]; ties are broken by
//! [`tie_break`].
//!
//! # What matches
//!
//! * One word of needle matches a candidate when its characters appear in the candidate in order
//!   (nucleo), case-insensitively unless the options say otherwise. For a path (a candidate with a
//!   separator in it) a character after a separator counts as the start of a word.
//! * A needle with whitespace is a multi-word name (`git ch`, `str tit`): it is split on
//!   whitespace and matched word by word, in order, against the candidate's words. Every needle
//!   word but the last must equal or be a prefix of its candidate word (case-folded); the last,
//!   still-typed word may match fuzzily. So `cd cr` does not match `commandline get-cursor`,
//!   though all its characters appear there in order. A needle that ends in whitespace has no
//!   still-typed word, so all its words are prefixes, and a separator must follow the last one
//!   (`git ` matches `git checkout`, not `git`).
//! * Only when nothing matches strongly (see [`Ranker::is_strong`]), a needle of four or more
//!   characters also matches a candidate that starts like it with one typo (two for eight or more
//!   characters): a transposed, missing, extra or wrong letter. Three letters match only a whole
//!   name with two neighbours swapped (`gti` for `git`). A typo match highlights nothing: it is a
//!   replacement, not a completion of what was typed.
//!
//! # The constants
//!
//! nucleo scores about 16 per matched character plus 8 per word start and a few points for
//! consecutive characters, so a four-character match scores 80 to 110. The bonuses are in those
//! units; [`PREFIX`] and [`EXACT`] are larger than the spread of nucleo's score for any needle a
//! person types, so a prefix match always ranks above a fuzzy-only match and an exact name above
//! both.

use nu_utils::IgnoreCaseExt;
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{Atom, AtomKind, CaseMatching, Normalization},
};
use std::cmp::Ordering;
use unicode_segmentation::UnicodeSegmentation;

/// A candidate (or a path's file name) that starts with the needle.
pub const PREFIX: i32 = 400;
/// A path whose last component, but not the whole path, starts with the needle.
pub const COMPONENT_PREFIX: i32 = 300;
/// A candidate (or a path's file name) that is the needle.
pub const EXACT: i32 = 1000;
/// A path whose matched characters are all in its file name.
pub const BASENAME: i32 = 10;
/// A dotfile when the needle does not start with a dot.
pub const HIDDEN: i32 = -60;
/// A command that takes the type piped into it, by [`Score::fits`].
pub const FITS: i32 = 30;
/// A command that is an error after the bar it would be written after, by [`Score::fits`]: more
/// than having been run often makes up for.
pub const MISFITS: i32 = -200;
/// A candidate that is only a typo away from the needle; one more per extra edit.
pub const TYPO: i32 = -2000;
/// Alignment points per typed character a match needs to count as strong.
pub const STRONG: i32 = 16;
/// Points per typed character for a whole name one typo away.
pub const WHOLE_TYPO: i32 = 32;
/// Points per typed character for a start of a name one typo away.
pub const PART_TYPO: i32 = 20;
/// Per edit beyond the first.
pub const TYPO_STEP: i32 = -200;
/// Per matched character that has the needle's exact case.
pub const CASE: i32 = 2;
/// A needle word that is a prefix of a candidate word (all but the last word of a needle).
const WORD_PREFIX: i32 = 20;

/// Why a candidate ranks where it does. The fields sum to [`Score::total`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Score {
    pub matched: i32,
    pub prefix: i32,
    pub exact: i32,
    pub basename: i32,
    pub hidden: i32,
    pub typo: i32,
    pub used: i32,
    pub git: i32,
    pub fits: i32,
}

impl Score {
    /// The sum of every term.
    pub fn total(&self) -> i32 {
        self.matched
            + self.prefix
            + self.exact
            + self.basename
            + self.hidden
            + self.typo
            + self.used
            + self.git
            + self.fits
    }
}

/// What the caller knows about a candidate besides its text. Both default to nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Boost {
    pub used: i32,
    pub git: i32,
}

/// A candidate that matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ranked {
    pub score: Score,
    /// The matched graphemes of the candidate. Empty for a typo, and for an empty needle.
    pub indices: Vec<usize>,
}

struct Word {
    graphemes: Vec<String>,
    atom: Atom,
}

/// A needle, ready to rank candidates against.
pub struct Ranker {
    needle: String,
    case_sensitive: bool,
    graphemes: Vec<String>,
    folded_graphemes: Vec<String>,
    words: Vec<Word>,
    blank_tail: bool,
    multiword: bool,
    matcher: Matcher,
}

fn config(path: bool) -> Config {
    let mut config = if path {
        Config::DEFAULT.match_paths()
    } else {
        Config::DEFAULT
    };
    config.prefer_prefix = true;
    config
}

fn is_separator(grapheme: &str) -> bool {
    grapheme == "/" || (cfg!(windows) && grapheme == "\\")
}

fn is_blank(grapheme: &str) -> bool {
    grapheme.chars().all(char::is_whitespace)
}

impl Ranker {
    /// A ranker for `needle`. `case_sensitive` makes a case mismatch a non-match instead of a
    /// smaller score.
    pub fn new(needle: &str, case_sensitive: bool) -> Self {
        let case = if case_sensitive {
            CaseMatching::Respect
        } else {
            CaseMatching::Ignore
        };
        let atom = |text: &str| Atom::new(text, case, Normalization::Smart, AtomKind::Fuzzy, false);
        let graphemes_of = |text: &str| text.graphemes(true).map(str::to_owned).collect();
        let trimmed = needle.trim_start();
        let multiword = trimmed.split_whitespace().nth(1).is_some()
            || (trimmed.ends_with(char::is_whitespace) && !trimmed.trim_end().is_empty());
        let words = if multiword {
            trimmed
                .split_whitespace()
                .map(|w| Word {
                    graphemes: graphemes_of(w),
                    atom: atom(w),
                })
                .collect()
        } else {
            vec![Word {
                graphemes: graphemes_of(needle),
                atom: atom(needle),
            }]
        };
        let graphemes: Vec<String> = graphemes_of(needle);
        let folded_graphemes = if case_sensitive {
            graphemes.clone()
        } else {
            graphemes.iter().map(|g| g.to_folded_case()).collect()
        };
        Self {
            needle: needle.to_owned(),
            case_sensitive,
            graphemes,
            folded_graphemes,
            words,
            blank_tail: multiword && trimmed.ends_with(char::is_whitespace),
            multiword,
            matcher: Matcher::new(config(false)),
        }
    }

    /// Whether the needle says nothing about order: empty, or only dashes.
    pub fn is_unranked(&self) -> bool {
        self.needle.chars().all(|c| c == '-')
    }

    pub fn needle(&self) -> &str {
        &self.needle
    }

    fn same(&self, hay: &str, needle: &str) -> bool {
        if self.case_sensitive || hay == needle {
            hay == needle
        } else if hay.is_ascii() && needle.is_ascii() {
            hay.eq_ignore_ascii_case(needle)
        } else {
            hay.to_folded_case() == needle.to_folded_case()
        }
    }

    fn starts_with(&self, hay: &[&str], needle: &[String]) -> bool {
        hay.len() >= needle.len() && hay.iter().zip(needle).all(|(h, n)| self.same(h, n))
    }

    fn fuzzy(&mut self, word: usize, text: &str, path: bool) -> Option<(i32, Vec<usize>)> {
        self.matcher.config = config(path);
        let mut buffer = Vec::new();
        // nucleo 0.3's constructor can index combining accents and CRLF wrongly in its ASCII fast path.
        let haystack = if text.is_ascii() && !text.contains('\r') {
            Utf32Str::Ascii(text.as_bytes())
        } else {
            buffer.extend(nucleo_matcher::chars::graphemes(text));
            Utf32Str::Unicode(&buffer)
        };
        let mut indices = Vec::new();
        let score = self.words[word]
            .atom
            .indices(haystack, &mut self.matcher, &mut indices)?;
        let indices = indices
            .into_iter()
            .map(|i| usize::try_from(i).unwrap_or(usize::MAX))
            .collect();
        Some((i32::from(score), indices))
    }

    fn case_bonus(&self, word: &[String], hay: &[&str], indices: &[usize]) -> i32 {
        let cased = |g: &str| g.to_lowercase() != g.to_uppercase();
        let matches = word
            .iter()
            .zip(indices)
            .filter(|(n, i)| hay.get(**i).is_some_and(|h| h == n && cased(h)))
            .count();
        CASE * i32::try_from(matches).unwrap_or(0)
    }

    /// Whether a match scored `score` reads as meant rather than scattered letters.
    pub fn is_strong(&self, score: &Score, indices: &[usize]) -> bool {
        let typed = self.graphemes.len();
        let compact = matches!(
            (indices.first(), indices.last()),
            (Some(first), Some(last)) if last - first < typed.saturating_mul(2)
        );
        let points = i32::try_from(typed).unwrap_or(i32::MAX);
        score.prefix > 0
            || score.exact > 0
            || (compact && score.matched >= STRONG.saturating_mul(points))
    }

    /// Rank `haystack`: `None` if it does not match the needle.
    pub fn rank(&mut self, haystack: &str, boost: Boost) -> Option<Ranked> {
        let graphemes: Vec<&str> = haystack.graphemes(true).collect();
        let path = graphemes.iter().any(|g| is_separator(g));
        let (matched, indices) = if self.needle.is_empty() {
            (0, Vec::new())
        } else if self.needle.chars().all(char::is_whitespace) {
            let at = haystack.find(&self.needle)?;
            let indices = haystack
                .grapheme_indices(true)
                .enumerate()
                .filter(|(_, (byte, _))| (at..at + self.needle.len()).contains(byte))
                .map(|(index, _)| index)
                .collect();
            (0, indices)
        } else if self.multiword {
            self.match_words(haystack, &graphemes)?
        } else {
            let (score, indices) = self.fuzzy(0, haystack, path)?;
            (
                score + self.case_bonus(&self.words[0].graphemes, &graphemes, &indices),
                indices,
            )
        };
        Some(Ranked {
            score: self.score(&graphemes, path, matched, &indices, boost),
            indices,
        })
    }

    fn match_words(&mut self, haystack: &str, graphemes: &[&str]) -> Option<(i32, Vec<usize>)> {
        let (mut words, mut start) = (Vec::new(), None);
        for (i, g) in graphemes.iter().enumerate() {
            match (is_blank(g), start) {
                (false, None) => start = Some(i),
                (true, Some(s)) => {
                    words.push((s, i));
                    start = None;
                }
                _ => {}
            }
        }
        words.extend(start.map(|s| (s, graphemes.len())));

        let offsets: Vec<usize> = haystack
            .grapheme_indices(true)
            .map(|(byte, _)| byte)
            .chain(std::iter::once(haystack.len()))
            .collect();

        let last = self.words.len() - 1;
        let (mut indices, mut matched, mut next, mut previous_end) = (Vec::new(), 0, 0, None);
        for k in 0..self.words.len() {
            let candidates = words.get(next..)?;
            let separator = |s: usize| s.checked_sub(1).filter(|_| k > 0);
            if k < last || self.blank_tail {
                let needle = &self.words[k].graphemes;
                let at = candidates
                    .iter()
                    .position(|&(s, e)| self.starts_with(&graphemes[s..e], needle))?;
                let (s, e) = candidates[at];
                indices.extend(separator(s));
                indices.extend(s..s + needle.len());
                matched += WORD_PREFIX + 16 * i32::try_from(needle.len()).unwrap_or(0);
                next += at + 1;
                previous_end = Some(e);
            } else {
                let mut best: Option<(i32, usize, Vec<usize>)> = None;
                for &(s, e) in candidates {
                    if let Some((score, local)) =
                        self.fuzzy(k, &haystack[offsets[s]..offsets[e]], false)
                    {
                        let global: Vec<usize> = local.iter().map(|i| s + i).collect();
                        let score =
                            score + self.case_bonus(&self.words[k].graphemes, graphemes, &global);
                        if best.as_ref().is_none_or(|(b, ..)| score > *b) {
                            best = Some((score, s, global));
                        }
                    }
                }
                let (score, s, global) = best?;
                indices.extend(separator(s));
                matched += score;
                indices.extend(global);
            }
        }
        if self.blank_tail {
            let after = previous_end?;
            if !graphemes.get(after).is_some_and(|g| is_blank(g)) {
                return None;
            }
            indices.push(after);
        }
        indices.sort_unstable();
        indices.dedup();
        Some((matched, indices))
    }

    fn last_component<'a, 'b>(&self, graphemes: &'a [&'b str]) -> (usize, &'a [&'b str]) {
        let end = graphemes.len() - usize::from(graphemes.last().is_some_and(|g| is_separator(g)));
        let start = graphemes[..end]
            .iter()
            .rposition(|g| is_separator(g))
            .map_or(0, |i| i + 1);
        (start, &graphemes[start..end])
    }

    fn score(
        &self,
        graphemes: &[&str],
        path: bool,
        matched: i32,
        indices: &[usize],
        boost: Boost,
    ) -> Score {
        let mut score = Score {
            matched,
            used: boost.used,
            git: boost.git,
            hidden: self.hidden(graphemes),
            ..Score::default()
        };
        if self.needle.is_empty() {
            return score;
        }
        let (start, component) = self.last_component(graphemes);
        let needle = &self.graphemes;
        let whole = match graphemes.split_last() {
            Some((last, rest)) if is_separator(last) => rest,
            _ => graphemes,
        };
        if self.starts_with(whole, needle) {
            score.prefix = PREFIX;
        } else if self.starts_with(component, needle) {
            score.prefix = COMPONENT_PREFIX;
        }
        let equals = |hay: &[&str]| hay.len() == needle.len() && self.starts_with(hay, needle);
        if equals(whole) || equals(component) {
            score.exact = EXACT;
        }
        if path && !indices.is_empty() && indices.iter().all(|i| *i >= start) {
            score.basename = BASENAME;
        }
        score
    }

    fn hidden(&self, graphemes: &[&str]) -> i32 {
        let (_, component) = self.last_component(graphemes);
        let dotfile = component.first() == Some(&".")
            && !matches!(component, ["."] | [".", "."])
            && component.len() > 1;
        let asked = self
            .needle
            .rsplit(['/', '\\'])
            .next()
            .is_some_and(|l| l.starts_with('.'))
            || self.needle.starts_with('.');
        if dotfile && !asked { HIDDEN } else { 0 }
    }

    /// Rank `haystack` as a typo of the needle, for when nothing matches.
    pub fn typo(&self, haystack: &str, boost: Boost) -> Option<Ranked> {
        let n = self.graphemes.len();
        if self.multiword || n < 3 {
            return None;
        }
        let swap_only = n == 3;
        let allowed = if n >= 8 { 2 } else { 1 };
        let graphemes: Vec<&str> = haystack.graphemes(true).collect();
        let (_, component) = self.last_component(&graphemes);
        let needle = &self.folded_graphemes;
        let longest = (n + allowed).min(component.len());
        let hay: Vec<String> = component[..longest]
            .iter()
            .map(|g| {
                if self.case_sensitive {
                    (*g).to_owned()
                } else {
                    g.to_folded_case()
                }
            })
            .collect();
        if swap_only {
            let swapped = hay.len() == n
                && (0..n - 1).any(|i| {
                    needle[i] == hay[i + 1]
                        && needle[i + 1] == hay[i]
                        && needle[i] != needle[i + 1]
                        && needle
                            .iter()
                            .zip(&hay)
                            .enumerate()
                            .all(|(j, (a, b))| j == i || j == i + 1 || a == b)
                });
            if !swapped {
                return None;
            }
        }
        let distances = prefix_distances(needle, &hay);
        let distance = (n.saturating_sub(allowed)..=longest)
            .filter(|&len| len > 0 && (!swap_only || len == n))
            .filter_map(|len| distances.get(len).copied())
            .min()?;
        if distance == 0 || distance > allowed {
            return None;
        }
        let whole = distances.get(component.len()) == Some(&distance);
        let typed = i32::try_from(n).unwrap_or(i32::MAX);
        let typo = if whole {
            WHOLE_TYPO.saturating_mul(typed).min(PREFIX - 1)
        } else {
            PART_TYPO.saturating_mul(typed) + TYPO_STEP * (i32::try_from(distance).unwrap_or(1) - 1)
        };
        Some(Ranked {
            score: Score {
                typo,
                used: boost.used,
                git: boost.git,
                hidden: self.hidden(&graphemes),
                ..Score::default()
            },
            indices: Vec::new(),
        })
    }
}

/// Optimal string alignment distance (insertions, deletions, substitutions, and adjacent
/// transpositions).
pub(crate) fn damerau_levenshtein<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    prefix_distances(a, b)[b.len()]
}

/// The [`damerau_levenshtein`] distances from `a` to each prefix of `b`, the empty one first: the
/// last row of one table, kept in a rolling 3-row buffer.
fn prefix_distances<T: PartialEq>(a: &[T], b: &[T]) -> Vec<usize> {
    let cols = b.len() + 1;
    let mut rows = vec![0usize; 3 * cols];
    let row = |i: usize| (i % 3) * cols;
    for (j, cell) in rows[..cols].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        let (this, up, up2) = (row(i), row(i - 1), row(i.wrapping_sub(2)));
        rows[this] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (rows[up + j] + 1)
                .min(rows[this + j - 1] + 1)
                .min(rows[up + j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[up2 + j - 2] + 1);
            }
            rows[this + j] = best;
        }
    }
    rows[row(a.len())..][..cols].to_vec()
}

/// How many slips apart `a` and `b` are, grapheme by grapheme and case aside.
pub fn slips(a: &str, b: &str) -> usize {
    let letters = |s: &str| {
        s.graphemes(true)
            .map(IgnoreCaseExt::to_folded_case)
            .collect::<Vec<_>>()
    };
    damerau_levenshtein(&letters(a), &letters(b))
}

/// How many [`slips`] `word` is from `name`, if so few that it was likely meant as it: one, and
/// one more for each four letters past the fourth. A short word is one letter away from too many
/// others to say which was meant, unless its letters are all there in the name (`gti`, `crgo`),
/// and one of one or two letters misspells none.
pub fn misspells(word: &str, name: &str) -> Option<usize> {
    let long = word.graphemes(true).count();
    let slips = slips(word, name);
    let within = match long {
        0..=2 => false,
        3..=4 => slips == 1 && has_letters_of(name, word),
        _ => slips <= long / 4,
    };
    (within && slips > 0).then_some(slips)
}

/// Whether each letter of `word` is one of `name`, however they are ordered.
fn has_letters_of(name: &str, word: &str) -> bool {
    let mut left: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
    (word.chars().flat_map(char::to_lowercase)).all(|letter| {
        let at = left.iter().position(|&other| other == letter);
        at.map(|at| left.swap_remove(at)).is_some()
    })
}

/// The name among `names` that `word` most likely [`misspells`]: the fewest slips first, then
/// the shortest.
pub fn nearest<'n>(word: &str, names: impl IntoIterator<Item = &'n str>) -> Option<&'n str> {
    (names.into_iter())
        .filter_map(|name| Some((misspells(word, name)?, name.len(), name)))
        .min_by_key(|&(slips, len, _)| (slips, len))
        .map(|(.., name)| name)
}

/// Compare two names so that `file2` comes before `file10`: runs of digits compare as numbers,
/// the rest by case-folded text, then as written. Streams chunks without heap allocation.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    fn next_chunk<'a>(s: &mut &'a str) -> Option<(bool, &'a str)> {
        let is_digit = s.chars().next()?.is_ascii_digit();
        let split = s
            .char_indices()
            .find(|(_, c)| c.is_ascii_digit() != is_digit)
            .map_or(s.len(), |(i, _)| i);
        let (head, rest) = s.split_at(split);
        *s = rest;
        Some((is_digit, head))
    }
    let (mut ra, mut rb) = (a, b);
    loop {
        match (next_chunk(&mut ra), next_chunk(&mut rb)) {
            (Some((da, x)), Some((db, y))) => {
                let order = if da && db {
                    let (x, y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                    x.len().cmp(&y.len()).then_with(|| x.cmp(y))
                } else if x.is_ascii() && y.is_ascii() {
                    x.bytes()
                        .map(|c| c.to_ascii_lowercase())
                        .cmp(y.bytes().map(|c| c.to_ascii_lowercase()))
                } else {
                    x.to_folded_case().cmp(&y.to_folded_case())
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return a.cmp(b),
        }
    }
}

/// How candidates of equal total are ordered: SemVer / natural version order for version-like
/// strings (`0.10.0 < 0.100.0`, `1.0.0-rc.1 < 1.0.0`), otherwise the shorter one, then natural
/// order.
pub fn tie_break(a: &str, b: &str) -> Ordering {
    match (
        nu_completion::is_version_like(a),
        nu_completion::is_version_like(b),
    ) {
        (true, true) => nu_completion::natural_version_cmp(a, b),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a
            .graphemes(true)
            .count()
            .cmp(&b.graphemes(true).count())
            .then_with(|| natural_cmp(a, b)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn rank(needle: &str, haystack: &str) -> Option<Ranked> {
        Ranker::new(needle, false).rank(haystack, Boost::default())
    }

    fn total(needle: &str, haystack: &str) -> i32 {
        rank(needle, haystack).map_or(i32::MIN, |r| r.score.total())
    }

    #[test]
    fn score_terms_hierarchy_paths_dotfiles_case_and_boost() {
        let s = rank("src", "src/main.rs").expect("matches").score;
        assert_eq!((s.prefix, s.exact), (PREFIX, 0));
        assert!(total("cargo", "cargo") > total("cargo", "cargo-nextest"));
        assert!(total("cargo", "cargo-nextest") > total("cargo", "c_a_r_g_o_x"));

        let r = rank("main", "src/main.rs").expect("matches");
        assert_eq!(
            (r.score.prefix, r.score.basename),
            (COMPONENT_PREFIX, BASENAME)
        );
        assert_eq!(
            rank("src/ma", "src/main.rs").expect("m").score.prefix,
            PREFIX
        );
        assert!(total("main", "src/main.rs") > total("main", "src/m_a_i_n.rs"));
        assert_eq!(rank("src", "crates/src/").expect("m").score.exact, EXACT);

        for (needle, hay, want_hidden) in [
            ("git", ".gitignore", HIDDEN),
            (".git", ".gitignore", 0),
            ("git", "src/.gitignore", HIDDEN),
            ("", ".config", HIDDEN),
            ("", "..", 0),
        ] {
            assert_eq!(
                rank(needle, hay).expect("m").score.hidden,
                want_hidden,
                "{needle:?} -> {hay:?}"
            );
        }

        assert!(total("Do", "Docs") > total("Do", "docs") && rank("do", "DOCS").is_some());
        assert!(
            Ranker::new("do", true)
                .rank("DOCS", Boost::default())
                .is_none()
        );
        assert_eq!(rank("z", "e\u{301}z").expect("m").indices, vec![1]);
        assert_eq!(rank("fob", "foo bar").expect("m").indices, vec![0, 1, 4]);

        let ranked = Ranker::new("b", false)
            .rank("build", Boost { used: 30, git: 5 })
            .expect("m");
        assert_eq!((ranked.score.used, ranked.score.git), (30, 5));
        assert!(ranked.score.total() > total("b", "bench"));
    }

    #[test]
    fn multi_word_typo_natural_order_and_slips() {
        #[rustfmt::skip]
        let multi = [
            ("cd cr", "commandline get-cursor", false), ("cd cr", "commandline set-cursor", false),
            ("str tit", "str title-case", true), ("git ch", "git checkout", true),
            ("g ch", "git checkout", true), ("GIT ch", "git checkout", true),
            ("gt ch", "git checkout", false), ("git cko", "git checkout", true),
            ("git zzz", "git checkout", false), ("git ch", "ch git", false),
            ("a c", "a b c", true), ("git ", "git checkout", true),
            ("git ", "git", false), ("t ", "to csv", true),
        ];
        for (needle, hay, matches) in multi {
            assert_eq!(
                rank(needle, hay).is_some(),
                matches,
                "{needle:?} vs {hay:?}"
            );
        }
        assert_eq!(
            rank("love spaces' ", "i love spaces' so much")
                .expect("m")
                .indices,
            (2..15).collect::<Vec<_>>()
        );
        assert_eq!(
            rank("git ch", "git checkout").expect("m").indices,
            vec![0, 1, 2, 3, 4, 5]
        );

        // spellchecker:off
        let typo = |n: &str, h: &str| Ranker::new(n, false).typo(h, Boost::default());
        for (n, h) in [
            ("gruop", "group-by"),
            ("grup", "group"),
            ("grroup", "group"),
            ("gtoup", "group"),
            ("configrutaion", "configuration"),
        ] {
            assert!(typo(n, h).is_some(), "{n} -> {h}");
        }
        let (found, whole) = (
            typo("gruop", "group-by").expect("typo"),
            typo("gruop", "group").expect("typo"),
        );
        assert!(found.indices.is_empty() && whole.indices.is_empty());
        assert!(whole.score.typo > found.score.typo);
        for (n, h) in [
            ("gru", "group"),
            ("grxxp", "group"),
            ("group", "group"),
            ("grooup", "grp"),
        ] {
            assert!(typo(n, h).is_none(), "{n} -> {h}");
        }

        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("file10", "file2"), Ordering::Greater);
        assert_eq!(natural_cmp("a01", "a1"), Ordering::Less);
        assert_eq!(natural_cmp("File1", "file1"), Ordering::Less);
        assert_eq!(tie_break("ab", "abc"), Ordering::Less);
        assert_eq!(tie_break("f2", "f10"), Ordering::Less);

        let dist = |a: &str, b: &str| {
            damerau_levenshtein(
                &a.chars().collect::<Vec<_>>(),
                &b.chars().collect::<Vec<_>>(),
            )
        };
        for (a, b, d) in [
            ("", "", 0),
            ("", "abc", 3),
            ("abc", "", 3),
            ("gti", "git", 1),
            ("kitten", "sitting", 3),
            ("ca", "abc", 3),
        ] {
            assert_eq!(dist(a, b), d);
        }
        let prefixes = |a: &str, b: &str| {
            prefix_distances(
                &a.chars().collect::<Vec<_>>(),
                &b.chars().collect::<Vec<_>>(),
            )
        };
        assert_eq!(prefixes("gruop", "group-by"), [5, 4, 3, 2, 2, 1, 2, 3, 4]);
        assert_eq!(prefixes("", "ab"), [0, 1, 2]);
        assert_eq!(slips("GIT", "gti"), 1);
        let meant = [
            ("gti", "git gist grep gti", Some("git")),
            ("crgo", "argo cargo", Some("cargo")),
            ("comit", "commit", Some("commit")),
            ("chekcuot", "checkout", Some("checkout")),
            ("zzzz", "git", None),
            // Other tools, that may well be meant.
            ("node", "code", None),
            ("npx", "nix", None),
            ("pacman", "podman", None),
            ("z", "zic ls", None),
            ("md", "md5", None),
        ];
        for (word, names, expected) in meant {
            assert_eq!(nearest(word, names.split(' ')), expected, "{word}");
        }
        // spellchecker:on
    }

    proptest! {
        #[test]
        fn score_breakdown_boost_monotonic_indices_and_idempotency(
            needle in "[a-dA-D_./ -]{0,5}",
            haystack in "[a-dA-D_./ -]{1,12}",
            case_sensitive in any::<bool>(),
            used in 0i32..40,
            git in -10i32..20,
        ) {
            let mut ranker = Ranker::new(&needle, case_sensitive);
            let boost = Boost { used, git };
            let first = ranker.rank(&haystack, boost);
            if let Some(ref ranked) = first {
                let s = ranked.score;
                prop_assert_eq!((s.used, s.git), (used, git));
                let graphemes = haystack.graphemes(true).count();
                prop_assert!(ranked.indices.windows(2).all(|w| w[0] < w[1]));
                prop_assert!(ranked.indices.iter().all(|&i| i < graphemes));
            }
            prop_assert_eq!(ranker.rank(&haystack, boost), first);
        }
    }
}
