use nu_protocol::{CompletionAlgorithm, CompletionSort};
use nu_utils::IgnoreCaseExt;
use std::{
    borrow::Cow, cmp::Ordering, collections::HashSet, fmt::Display, path::PathBuf, sync::Arc,
};
use unicode_segmentation::UnicodeSegmentation;

use super::{
    Context, SemanticSuggestion, Trace,
    quote::QUOTES,
    rank::{Boost, FITS, Ranked, Ranker, Score, tie_break},
    usage::{Asking, UsageIndex, Used, unix_now},
};

/// Describes how suggestions should be matched.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum MatchAlgorithm {
    /// Only show suggestions which begin with the given input (e.g. `"git switch"` for `"git sw"`).
    Prefix,
    /// Show suggestions containing the input chars in order, ranked best first (see [`super::rank`]).
    Fuzzy,
}

type BoostFn<'a> = Box<dyn Fn(&str) -> Boost + 'a>;

/// The order matches are offered in.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Order {
    /// Best first; ties, and everything while nothing is typed, by name.
    #[default]
    Ranked,
    /// Best first; ties, and everything while nothing is typed, as given: for a list with an
    /// order of its own (units, months, operators).
    RankedThenGiven,
    /// As given.
    Given,
}

pub struct NuMatcher<'a, T> {
    options: &'a CompletionOptions,
    order: Order,
    strip_quotes: bool,
    mode: Mode,
    boost: Option<BoostFn<'a>>,
    fits: Option<&'a HashSet<String>>,
    typos: bool,
    matches: Vec<Matched<T>>,
    slips: Vec<Matched<T>>,
}

enum Mode {
    Prefix(String),
    Fuzzy(Box<Ranker>),
}

/// A candidate that matched: what was matched (`haystack`) and how well.
pub struct Matched<T> {
    pub item: T,
    haystack: String,
    pub indices: Vec<usize>,
    pub score: Option<Score>,
}

impl<T> Matched<T> {
    fn total(&self) -> i32 {
        self.score.map_or(0, |s| s.total())
    }
}

/// Filters and sorts suggestions
impl<'a, T> NuMatcher<'a, T> {
    pub fn new(
        needle: impl AsRef<str>,
        options: &CompletionOptions,
        order: Order,
    ) -> NuMatcher<'_, T> {
        let mut matcher = Self::literal(needle.as_ref().trim_matches(QUOTES), options, order);
        matcher.strip_quotes = true;
        matcher
    }

    /// Match already-decoded text, keeping literal quotes in the needle and the candidates.
    pub fn literal(
        needle: impl AsRef<str>,
        options: &CompletionOptions,
        order: Order,
    ) -> NuMatcher<'_, T> {
        let needle = needle.as_ref();
        let mode = match options.match_algorithm {
            MatchAlgorithm::Prefix if options.case_sensitive => Mode::Prefix(needle.to_owned()),
            MatchAlgorithm::Prefix => Mode::Prefix(needle.to_folded_case()),
            MatchAlgorithm::Fuzzy => {
                Mode::Fuzzy(Box::new(Ranker::new(needle, options.case_sensitive)))
            }
        };
        NuMatcher {
            options,
            order,
            strip_quotes: false,
            mode,
            boost: None,
            fits: None,
            typos: true,
            matches: Vec::new(),
            slips: Vec::new(),
        }
    }

    pub(crate) fn with_typos(mut self, typos: bool) -> Self {
        self.typos = typos;
        self
    }

    pub fn with_boost(mut self, boost: impl Fn(&str) -> Boost + 'a) -> Self {
        self.boost = Some(Box::new(boost));
        self
    }

    pub(crate) fn with_fits(mut self, fits: &'a HashSet<String>) -> Self {
        self.fits = Some(fits);
        self
    }

    pub(crate) fn with_usage(
        self,
        usage: Option<&'a Arc<UsageIndex>>,
        kind: Used,
        asking: Asking<'a>,
    ) -> Self {
        match usage {
            Some(usage) => self.with_boost(move |name| usage.boost(kind, name, &asking)),
            None => self,
        }
    }

    fn matches_aux(&mut self, quoted: &str, item: Option<T>) -> Option<Vec<usize>> {
        let haystack = if self.strip_quotes {
            quoted.trim_start_matches(QUOTES)
        } else {
            quoted
        };
        let offset = quoted.len() - haystack.len();
        let offset = if offset == 0 || quoted.is_ascii() {
            offset
        } else {
            quoted
                .grapheme_indices(true)
                .take_while(|(start, _)| *start <= offset)
                .count()
                .saturating_sub(1)
        };
        let haystack = if self.strip_quotes {
            haystack.trim_end_matches(QUOTES)
        } else {
            haystack
        };
        let (score, indices, slip) = match &mut self.mode {
            Mode::Prefix(needle) => (
                None,
                prefix_indices(haystack, needle, self.options.case_sensitive)?,
                false,
            ),
            Mode::Fuzzy(ranker) => {
                let boost = self.boost.as_ref().map_or_default(|f| f(haystack));
                // A name is a slip of what was typed only when it does not match as typed.
                let (Ranked { mut score, indices }, slip) = match ranker.rank(haystack, boost) {
                    Some(ranked) => (ranked, false),
                    None => (ranker.typo(haystack, boost).filter(|_| self.typos)?, true),
                };
                if self.fits.is_some_and(|fits| fits.contains(haystack)) {
                    score.fits = FITS;
                }
                (Some(score), indices, slip)
            }
        };
        let indices: Vec<usize> = indices.into_iter().map(|i| offset + i).collect();
        if let Some(item) = item {
            let found = Matched {
                item,
                haystack: haystack.to_owned(),
                score,
                indices: indices.clone(),
            };
            if slip {
                self.slips.push(found);
            } else {
                self.matches.push(found);
            }
        }
        Some(indices)
    }

    /// Add the given item if the given haystack matches the needle.
    pub fn add(&mut self, haystack: impl AsRef<str>, item: T) -> bool {
        self.matches_aux(haystack.as_ref(), Some(item)).is_some()
    }

    /// Check if the given haystack matches the needle without adding it as a result.
    pub fn check_match(&mut self, haystack: &str) -> Option<Vec<usize>> {
        self.matches_aux(haystack, None)
    }

    fn sort(&mut self) {
        let keep_order = self.order == Order::RankedThenGiven;
        match &self.mode {
            Mode::Prefix(needle) if keep_order && needle.is_empty() => {}
            Mode::Prefix(needle)
                if self.options.sort == CompletionSort::Smart
                    && !self.matches.is_empty()
                    && if needle.is_empty() {
                        self.matches
                            .iter()
                            .all(|m| nu_completion::is_version_like(&m.haystack))
                    } else {
                        self.matches
                            .iter()
                            .any(|m| nu_completion::is_version_like(&m.haystack))
                    } =>
            {
                let cs = self.options.case_sensitive;
                self.matches.sort_by(|a, b| {
                    match (
                        nu_completion::is_version_like(&a.haystack),
                        nu_completion::is_version_like(&b.haystack),
                    ) {
                        (true, true) => {
                            nu_completion::natural_version_cmp(&a.haystack, &b.haystack)
                        }
                        (true, false) => Ordering::Less,
                        (false, true) => Ordering::Greater,
                        (false, false) if cs => a.haystack.cmp(&b.haystack),
                        (false, false) => a
                            .haystack
                            .to_folded_case()
                            .cmp(&b.haystack.to_folded_case())
                            .then_with(|| a.haystack.cmp(&b.haystack)),
                    }
                });
            }
            Mode::Prefix(_) if self.options.case_sensitive => {
                self.matches.sort_by(|a, b| a.haystack.cmp(&b.haystack));
            }
            Mode::Prefix(_) => self.matches.sort_by_cached_key(|found| {
                (found.haystack.to_folded_case(), found.haystack.clone())
            }),
            Mode::Fuzzy(ranker) => {
                let nothing_typed = ranker.is_unranked();
                let sort = self.options.sort;
                for found in [&mut self.matches, &mut self.slips] {
                    match sort {
                        CompletionSort::Alphabetical => {
                            found.sort_by(|a, b| a.haystack.cmp(&b.haystack))
                        }
                        CompletionSort::Smart => found.sort_by(|a, b| {
                            b.total().cmp(&a.total()).then_with(|| {
                                match (nothing_typed, keep_order) {
                                    (true, true) => Ordering::Equal,
                                    (true, false) => a.haystack.cmp(&b.haystack),
                                    (false, _) => tie_break(&a.haystack, &b.haystack),
                                }
                            })
                        }),
                    }
                }
            }
        }
    }

    /// Sort and return all the matches, along with their match indices
    #[cfg(test)]
    pub fn results(self) -> Vec<(T, Vec<usize>)> {
        self.results_ranked()
            .into_iter()
            .map(|found| (found.item, found.indices))
            .collect()
    }

    #[cfg(test)]
    pub fn results_ranked(self) -> Vec<Matched<T>> {
        self.finish().0
    }

    /// What is offered, best first, and what matched and is not offered, each with why.
    ///
    /// A name whose letters are only scattered through it is no match. A name that is a typo
    /// away is offered when nothing was typed well enough to be meant: beside a name that
    /// begins with what was typed, or is it, a correction is a line more to read past, and one
    /// that appears as the name is typed out.
    fn finish(mut self) -> (Vec<Matched<T>>, Vec<(String, &'static str)>) {
        if self.order != Order::Given {
            self.sort();
        }
        let Self {
            mode,
            matches,
            slips,
            ..
        } = self;
        let Mode::Fuzzy(ranker) = mode else {
            return (matches, Vec::new());
        };
        let unranked = ranker.is_unranked();
        let (matches, scattered): (Vec<_>, Vec<_>) = matches
            .into_iter()
            .partition(|found| unranked || jumps(&found.haystack, ranker.needle()) <= 1);
        let left = |found: Vec<Matched<T>>, why| found.into_iter().map(move |f| (f.haystack, why));
        let mut left_out: Vec<_> = left(scattered, SCATTERED).collect();
        let strong = unranked
            || matches
                .iter()
                .any(|f| f.score.is_some_and(|s| ranker.is_strong(&s, &f.indices)));
        let shown = if strong {
            left_out.extend(left(slips, CORRECTION));
            matches
        } else {
            let mut all: Vec<_> = slips.into_iter().chain(matches).collect();
            all.sort_by(|a, b| {
                b.total()
                    .cmp(&a.total())
                    .then_with(|| tie_break(&a.haystack, &b.haystack))
            });
            all
        };
        (shown, left_out)
    }
}

/// Why a name that holds every letter typed is not offered.
const SCATTERED: &str = "its letters are scattered through the name";
/// Why a name that is a typo away from what was typed is not offered.
const CORRECTION: &str = "typo correction not shown: a better match exists";

fn prefix_indices(haystack: &str, needle: &str, case_sensitive: bool) -> Option<Vec<usize>> {
    let folded = if case_sensitive {
        Cow::Borrowed(haystack)
    } else {
        Cow::Owned(haystack.to_folded_case())
    };
    if !folded.starts_with(needle) {
        return None;
    }
    if haystack.is_ascii() && !haystack.contains('\r') {
        return Some((0..needle.len()).collect());
    }
    let mut end = 0;
    let covered = haystack.graphemes(true).map_while(|g| {
        (end < needle.len()).then(|| {
            let same_len = case_sensitive
                || g.is_ascii()
                || folded
                    .get(end..end + g.len())
                    .is_some_and(|f| g.eq_ignore_case(f));
            end += if same_len {
                g.len()
            } else {
                g.to_folded_case().len()
            };
        })
    });
    Some((0..covered.count()).collect())
}

/// Fewest mid-word jumps required for `needle` across `haystack`.
pub(crate) fn jumps(haystack: &str, needle: &str) -> usize {
    if needle.chars().all(char::is_whitespace) {
        return 0;
    }
    let hay: Vec<char> = haystack.chars().collect();
    let starts = |at: usize| match at.checked_sub(1).map(|b| hay[b]) {
        None => true,
        Some(b) => !b.is_alphanumeric() || (b.is_lowercase() && hay[at].is_uppercase()),
    };
    let fewer = |a: Option<usize>, b: Option<usize>| match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let (mut best, mut next) = (vec![None; hay.len()], vec![None; hay.len()]);
    for (index, letter) in needle.chars().filter(|c| !c.is_whitespace()).enumerate() {
        next.fill(None);
        let mut before: Option<usize> = None;
        for at in 0..hay.len() {
            if index > 0 && at >= 2 {
                before = fewer(before, best[at - 2]);
            }
            if hay[at].to_lowercase().eq(letter.to_lowercase()) {
                let jump = usize::from(!starts(at));
                next[at] = if index == 0 {
                    Some(jump)
                } else {
                    fewer(
                        at.checked_sub(1).and_then(|b| best[b]),
                        before.map(|c| c + jump),
                    )
                };
            }
        }
        std::mem::swap(&mut best, &mut next);
    }
    best.into_iter().flatten().min().unwrap_or(usize::MAX)
}

/// What a source offers for the token, before ranking.
pub(crate) struct Candidates<T = SemanticSuggestion> {
    pub(crate) items: Vec<(String, T)>,
    pub(crate) needle: Option<String>,
    pub(crate) options: Option<CompletionOptions>,
    pub(crate) used: Option<Used>,
    pub(crate) beneath: Option<PathBuf>,
    pub(crate) filter: bool,
    pub(crate) order: Order,
    pub(crate) partial: bool,
    pub(crate) typos: bool,
    pub(crate) fits: HashSet<String>,
    pub(crate) literal: bool,
}

impl<T> Default for Candidates<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            needle: None,
            options: None,
            used: None,
            beneath: None,
            filter: true,
            order: Order::Ranked,
            partial: false,
            typos: true,
            fits: HashSet::new(),
            literal: false,
        }
    }
}

impl<T> Candidates<T> {
    pub(crate) fn push_as(&mut self, haystack: impl Into<String>, item: T) {
        self.items.push((haystack.into(), item));
    }

    fn matched(
        self,
        ctx: &Context,
        describe: impl Fn(&T) -> Option<String>,
        trace: Option<&Trace>,
    ) -> Vec<Matched<T>> {
        let Self {
            items,
            needle,
            options,
            used,
            beneath,
            order,
            fits,
            typos,
            literal,
            ..
        } = self;
        let own_options = options.as_ref().is_some_and(|own| {
            own.case_sensitive != ctx.options.case_sensitive
                || own.match_algorithm != ctx.options.match_algorithm
                || own.match_description != ctx.options.match_description
        });
        let options = options.as_ref().unwrap_or(ctx.options);
        let needle = needle.unwrap_or_else(|| ctx.prefix_str().into_owned());
        let ranked_by_use = used.is_some() && ctx.usage.is_some();
        let head = ranked_by_use.then(|| ctx.command_head()).flatten();
        let cwd = ranked_by_use
            .then(|| {
                ctx.working_set
                    .permanent_state
                    .cwd_as_string(Some(ctx.stack))
                    .ok()
            })
            .flatten();
        let matcher = if literal {
            NuMatcher::literal(&needle, options, order)
        } else {
            NuMatcher::new(&needle, options, order)
        };
        let mut matcher = matcher.with_typos(typos);
        if let Some(kind) = used {
            matcher = matcher.with_usage(
                ctx.usage,
                kind,
                Asking {
                    head: head.as_deref(),
                    cwd: cwd.as_deref(),
                    beneath: beneath.as_deref(),
                    nothing_typed: needle.trim_matches(QUOTES).is_empty(),
                    now: unix_now(),
                },
            );
        }
        if !fits.is_empty() {
            matcher = matcher.with_fits(&fits);
        }

        // Each item says whether it was found by its description, which shows nothing of its
        // value as found.
        for (haystack, item) in items {
            let text = trace.map(|_| haystack.clone());
            let added = if !options.match_description || matcher.check_match(&haystack).is_some() {
                matcher.add(haystack, (false, item))
            } else if let Some(desc) = describe(&item)
                && matcher.check_match(&desc).is_some()
            {
                matcher.add(desc, (true, item))
            } else {
                false
            };
            if let (false, Some(trace), Some(text)) = (added, trace, text) {
                let reason = if own_options {
                    "filtered by the completer's options".to_owned()
                } else {
                    format!("no match for {:?}", needle.trim_matches(QUOTES))
                };
                trace.dropped(None, text, reason);
            }
        }
        let (matched, left_out) = matcher.finish();
        if let Some(trace) = trace {
            for (text, why) in left_out {
                trace.dropped(None, text, why);
            }
        }
        matched
            .into_iter()
            .map(
                |Matched {
                     item: (by_description, item),
                     haystack,
                     indices,
                     score,
                 }| Matched {
                    item,
                    haystack,
                    indices: if by_description { Vec::new() } else { indices },
                    score,
                },
            )
            .collect()
    }

    pub(crate) fn ranked(self, ctx: &Context) -> Vec<Matched<T>> {
        self.matched(ctx, |_| None, None)
    }
}

impl Candidates<SemanticSuggestion> {
    pub(crate) fn push(&mut self, suggestion: SemanticSuggestion) {
        self.push_as(suggestion.suggestion.display_value().to_owned(), suggestion);
    }

    pub(crate) fn kept(suggestions: Vec<SemanticSuggestion>) -> Self {
        Self {
            items: suggestions
                .into_iter()
                .map(|s| (String::new(), s))
                .collect(),
            filter: false,
            ..Self::default()
        }
    }

    pub(crate) fn suggestions(self, ctx: &Context) -> Vec<SemanticSuggestion> {
        if !self.filter {
            return self.items.into_iter().map(|(_, item)| item).collect();
        }
        let needle = self
            .needle
            .clone()
            .unwrap_or_else(|| ctx.prefix_str().into_owned());
        let split = self.split(&needle);
        let mut found: Vec<SemanticSuggestion> = self
            .matched(ctx, |item| item.suggestion.description.clone(), ctx.trace)
            .into_iter()
            .map(|found| {
                let mut s = found.item;
                s.suggestion.match_indices = Some(found.indices);
                if found.score.is_some_and(|score| score.typo != 0) {
                    s.detail.fixes = Some(needle.clone());
                }
                s.score = found.score;
                s
            })
            .collect();
        if let Some(split) = split.filter(|_| {
            !found
                .iter()
                .any(|i| i.score.is_some_and(|s| s.prefix > 0 || s.exact > 0))
        }) {
            found.insert(0, split);
        }
        for item in &mut found {
            if item.detail.fixes.is_some() {
                item.suggestion.match_indices = Some(Vec::new());
            }
        }
        found
    }

    fn split(&self, needle: &str) -> Option<SemanticSuggestion> {
        let (haystack, item) = self
            .items
            .iter()
            .filter(|(h, item)| {
                h.chars().count() >= 2
                    && item.suggestion.value == *h
                    && needle.len() > h.len()
                    && needle.starts_with(h.as_str())
                    // A space forgotten is told of a word, not of text that has one already.
                    && !needle.contains(char::is_whitespace)
            })
            .max_by_key(|(h, _)| h.len())?;
        super::taking::space_between(item, haystack, &needle[haystack.len()..], needle)
    }
}

impl From<CompletionAlgorithm> for MatchAlgorithm {
    fn from(value: CompletionAlgorithm) -> Self {
        match value {
            CompletionAlgorithm::Prefix => MatchAlgorithm::Prefix,
            // Deprecated: a substring is a fuzzy match.
            CompletionAlgorithm::Substring | CompletionAlgorithm::Fuzzy => MatchAlgorithm::Fuzzy,
        }
    }
}

impl TryFrom<String> for MatchAlgorithm {
    type Error = InvalidMatchAlgorithm;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "prefix" => Ok(Self::Prefix),
            // Deprecated: a substring is a fuzzy match.
            "substring" | "fuzzy" => Ok(Self::Fuzzy),
            _ => Err(InvalidMatchAlgorithm::Unknown),
        }
    }
}

#[derive(Debug)]
pub enum InvalidMatchAlgorithm {
    Unknown,
}

impl Display for InvalidMatchAlgorithm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            InvalidMatchAlgorithm::Unknown => write!(f, "unknown match algorithm"),
        }
    }
}

impl std::error::Error for InvalidMatchAlgorithm {}

#[derive(Clone)]
pub struct CompletionOptions {
    pub case_sensitive: bool,
    pub match_algorithm: MatchAlgorithm,
    pub sort: CompletionSort,
    pub match_description: bool,
}

impl Default for CompletionOptions {
    fn default() -> Self {
        Self {
            case_sensitive: true,
            match_algorithm: MatchAlgorithm::Fuzzy,
            sort: Default::default(),
            match_description: false,
        }
    }
}

#[cfg(test)]
mod test {
    use rstest::rstest;

    use super::{Boost, CompletionOptions, MatchAlgorithm, Matched, NuMatcher, Order, jumps};

    #[rstest]
    #[case(MatchAlgorithm::Prefix, "example text", "", true)]
    #[case(MatchAlgorithm::Prefix, "example text", "examp", true)]
    #[case(MatchAlgorithm::Prefix, "example text", "text", false)]
    #[case(MatchAlgorithm::Fuzzy, "example text", "", true)]
    #[case(MatchAlgorithm::Fuzzy, "example text", "examp", true)]
    #[case(MatchAlgorithm::Fuzzy, "example text", "ext", true)]
    // Letters scattered through the words, as these are, do not read as meant.
    #[case(MatchAlgorithm::Fuzzy, "example text", "mplxt", false)]
    #[case(MatchAlgorithm::Fuzzy, "example text", "mpp", false)]
    fn match_algorithm_simple(
        #[case] match_algorithm: MatchAlgorithm,
        #[case] haystack: &str,
        #[case] needle: &str,
        #[case] should_match: bool,
    ) {
        let options = CompletionOptions {
            match_algorithm,
            ..Default::default()
        };
        let mut matcher = NuMatcher::new(needle, &options, Order::Ranked);
        matcher.add(haystack, haystack);
        let results: Vec<_> = matcher.results().iter().map(|r| r.0).collect();
        if should_match {
            assert_eq!(vec![haystack], results);
        } else {
            assert_ne!(vec![haystack], results);
        }
    }

    #[test]
    fn match_algorithm_fuzzy_sort_score() {
        let options = CompletionOptions {
            match_algorithm: MatchAlgorithm::Fuzzy,
            ..Default::default()
        };
        let mut matcher = NuMatcher::new("fob", &options, Order::Ranked);
        for item in ["foo/bar", "fob", "foo bar"] {
            matcher.add(item, item);
        }
        // Sort by score, then in alphabetical order
        assert_eq!(
            vec![
                ("fob", vec![0, 1, 2]),
                ("foo bar", vec![0, 1, 4]),
                ("foo/bar", vec![0, 1, 4])
            ],
            matcher.results()
        );
    }

    #[test]
    fn match_algorithm_fuzzy_sort_strip() {
        let options = CompletionOptions {
            match_algorithm: MatchAlgorithm::Fuzzy,
            ..Default::default()
        };
        let mut matcher = NuMatcher::new("'love spaces' ", &options, Order::Ranked);
        for item in [
            "'i love spaces'",
            "'i love spaces' so much",
            "'lovespaces' ",
        ] {
            matcher.add(item, item);
        }
        // Make sure the spaces are respected
        assert_eq!(
            vec![(
                "'i love spaces' so much",
                vec![3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
            )],
            matcher.results()
        );
    }

    #[test]
    fn grapheme_indices_tie_breaks_multiword_typos_boost_and_jumps() {
        for (match_algorithm, case_sensitive, needle, haystack, expected) in [
            (
                MatchAlgorithm::Prefix,
                false,
                "STRASSE",
                "Straße",
                vec![0, 1, 2, 3, 4, 5],
            ),
            (MatchAlgorithm::Prefix, false, "ss", "ß", vec![0]),
            (MatchAlgorithm::Prefix, false, "i", "İx", vec![0]),
            (MatchAlgorithm::Fuzzy, false, "z", "e\u{301}z", vec![1]),
            (MatchAlgorithm::Fuzzy, true, "z", "\"e\u{301}z\"", vec![2]),
            (MatchAlgorithm::Fuzzy, true, "x", "\"\u{301}x\"", vec![1]),
            (
                MatchAlgorithm::Prefix,
                true,
                "a\r\nb",
                "a\r\nb",
                vec![0, 1, 2],
            ),
            (
                MatchAlgorithm::Prefix,
                false,
                "A\r\nB",
                "'a\r\nb'",
                vec![1, 2, 3],
            ),
            (MatchAlgorithm::Fuzzy, false, "b", "a\r\nb", vec![2]),
            (MatchAlgorithm::Fuzzy, true, "b", "\"a\r\nb\"", vec![3]),
            (MatchAlgorithm::Prefix, false, "k", "Kx", vec![0]),
            (MatchAlgorithm::Prefix, false, "ι", "ΐx", vec![0]),
        ] {
            let options = CompletionOptions {
                match_algorithm,
                case_sensitive,
                ..Default::default()
            };
            let mut matcher = NuMatcher::new(needle, &options, Order::Ranked);
            assert_eq!(matcher.check_match(haystack), Some(expected.clone()));
            assert!(matcher.add(haystack, haystack));
            assert_eq!(matcher.results(), vec![(haystack, expected)]);
        }

        let fuzzy = CompletionOptions {
            case_sensitive: false,
            match_algorithm: MatchAlgorithm::Fuzzy,
            ..Default::default()
        };
        let offered = |needle: &str, items: &[&'static str]| -> Vec<&'static str> {
            let mut m = NuMatcher::new(needle, &fuzzy, Order::Ranked);
            for &it in items {
                m.add(it, it);
            }
            m.results().into_iter().map(|(item, _)| item).collect()
        };

        assert_eq!(
            offered("fi", &["file10", "file2", "file1"]),
            vec!["file1", "file2", "file10"]
        );
        assert_eq!(
            offered("ab", &["abcd", "abc", "abcde"]),
            vec!["abc", "abcd", "abcde"]
        );
        assert_eq!(offered("", &["b", "aa", "c"]), vec!["aa", "b", "c"]);
        assert_eq!(
            offered("-", &["-h", "--mod", "--help"]),
            vec!["--help", "--mod", "-h"]
        );
        assert_eq!(offered("a", &["a1", "A1"]), vec!["a1", "A1"]);
        let cmds = [
            "commandline get-cursor",
            "commandline set-cursor",
            "cd",
            "str title-case",
        ];
        assert!(offered("cd cr", &cmds).is_empty());
        assert_eq!(offered("str tit", &cmds), vec!["str title-case"]);
        let git = [
            "git add",
            "git branch",
            "git checkout",
            "git cherry",
            "git cherry-pick",
            "git commit",
        ];
        assert_eq!(
            offered("git ch", &git),
            vec![
                "git cherry",
                "git checkout",
                "git cherry-pick",
                "git branch"
            ]
        );

        let is_typo = |found: &Matched<&str>| found.score.is_some_and(|s| s.typo != 0);
        let mut typo_matcher = NuMatcher::new("gruop", &fuzzy, Order::Ranked); // spellchecker:disable-line
        for item in ["group-by", "grep", "glob"] {
            typo_matcher.add(item, item);
        }
        assert_eq!(
            typo_matcher
                .results_ranked()
                .into_iter()
                .map(|f| (is_typo(&f), f.item, f.indices))
                .collect::<Vec<_>>(),
            vec![(true, "group-by", vec![])]
        );
        let mut scattered = NuMatcher::new("gruop", &fuzzy, Order::Ranked); // spellchecker:disable-line
        scattered.add("grxuxoxp", "scattered");
        scattered.add("group-by", "group-by");
        assert_eq!(
            scattered
                .results_ranked()
                .into_iter()
                .map(|f| (is_typo(&f), f.item))
                .collect::<Vec<_>>(),
            vec![(true, "group-by")]
        );

        let mut boosted = NuMatcher::new("b", &fuzzy, Order::Ranked).with_boost(|name| Boost {
            used: if name == "build" { 50 } else { 0 },
            git: 0,
        });
        for item in ["bench", "build", "bin"] {
            boosted.add(item, item);
        }
        assert_eq!(
            boosted
                .results()
                .into_iter()
                .map(|(item, _)| item)
                .collect::<Vec<_>>(),
            vec!["build", "bin", "bench"]
        );

        assert_eq!(
            (
                jumps("select", "sel"),
                jumps("git-commit-msg", "gcm"),
                jumps("tui select", "selec") // spellchecker:disable-line
            ),
            (0, 0, 0)
        );
        assert_eq!(jumps("scselect", "selec"), 1); // spellchecker:disable-line
        assert!(jumps("swift-package-collection", "selec") >= 2); // spellchecker:disable-line
        assert!(jumps("math product", "apr") >= jumps("math product", "ap"));
    }
}
