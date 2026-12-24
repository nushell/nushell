use nu_completion::{is_version_like, natural_version_cmp};
use nu_protocol::{CompletionAlgorithm, CompletionSort};
use nu_utils::IgnoreCaseExt;
use std::{
    borrow::Cow, cmp::Ordering, collections::HashMap, fmt::Display, ops::Range, path::PathBuf,
};
use unicode_segmentation::UnicodeSegmentation;

use super::{
    Context, SemanticSuggestion, Trace,
    quote::QUOTES,
    rank::{Boost, Ranked, Ranker, Score, tie_break},
    usage::{Asking, Used, unix_now},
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

/// Reads names for what was typed: whether one matches, where, and how well.
pub(crate) struct NuMatcher<'a> {
    options: CompletionOptions,
    strip_quotes: bool,
    mode: Mode,
    boost: Option<BoostFn<'a>>,
    fits: Option<&'a HashMap<String, i32>>,
    typos: bool,
}

enum Mode {
    /// What a name begins with: the needle as it is matched (folded unless the match is
    /// case-sensitive), and as it was typed.
    Prefix {
        needle: String,
        typed: String,
    },
    Fuzzy(Box<Ranker>),
}

/// How far a match can be taken to be what was meant, which decides whether it is offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    /// What was typed begins it, or stands close together in it.
    Strong,
    Weak,
    /// It is what was typed but for a typo. Beside a strong match a correction is a line more
    /// to read past, and one that appears as the name is typed out.
    Slip,
    /// Every letter typed is somewhere in it, which is no match.
    Scattered,
}

/// How a name matched.
pub(crate) struct Found {
    /// The part of the name that was matched: all of it, or what its quotes hold.
    bare: Range<usize>,
    pub(crate) indices: Vec<usize>,
    pub(crate) score: Option<Score>,
    standing: Standing,
}

/// An item that matched, by the text it was matched by.
pub(crate) struct Matched<T> {
    pub(crate) item: T,
    haystack: String,
    pub(crate) indices: Vec<usize>,
    pub(crate) score: Option<Score>,
    standing: Standing,
}

impl<T> Matched<T> {
    fn new(item: T, mut haystack: String, found: Found) -> Self {
        haystack.truncate(found.bare.end);
        haystack.drain(..found.bare.start);
        Self {
            item,
            haystack,
            indices: found.indices,
            score: found.score,
            standing: found.standing,
        }
    }

    fn total(&self) -> i32 {
        self.score.map_or(0, |s| s.total())
    }
}

impl NuMatcher<'_> {
    pub(crate) fn new(needle: &str, options: CompletionOptions) -> Self {
        Self {
            strip_quotes: true,
            ..Self::literal(needle.trim_matches(QUOTES), options)
        }
    }

    /// Match already-decoded text, keeping literal quotes in the needle and the names.
    pub(crate) fn literal(needle: &str, options: CompletionOptions) -> Self {
        let mode = match options.match_algorithm {
            MatchAlgorithm::Prefix => Mode::Prefix {
                needle: match options.case_sensitive {
                    true => needle.to_owned(),
                    false => needle.to_folded_case(),
                },
                typed: needle.to_owned(),
            },
            MatchAlgorithm::Fuzzy => {
                Mode::Fuzzy(Box::new(Ranker::new(needle, options.case_sensitive)))
            }
        };
        Self {
            options,
            strip_quotes: false,
            mode,
            boost: None,
            fits: None,
            typos: true,
        }
    }

    pub(crate) fn matches(&mut self, name: &str) -> bool {
        self.find(name).is_some()
    }

    /// How `name` matches what was typed, or `None` where it does not.
    pub(crate) fn find(&mut self, name: &str) -> Option<Found> {
        let bare = if self.strip_quotes {
            let start = name.len() - name.trim_start_matches(QUOTES).len();
            start..start + name[start..].trim_end_matches(QUOTES).len()
        } else {
            0..name.len()
        };
        let text = &name[bare.clone()];
        let (score, mut indices, standing) = match &mut self.mode {
            Mode::Prefix { needle, .. } => (
                None,
                prefix_indices(text, needle, self.options.case_sensitive)?,
                Standing::Strong,
            ),
            Mode::Fuzzy(ranker) => {
                let boost = self.boost.as_ref().map_or_default(|f| f(text));
                // A name is a slip of what was typed only when it does not match as typed.
                let (Ranked { mut score, indices }, standing) = match ranker.rank(text, boost) {
                    Some(ranked) => {
                        let standing = if ranker.is_unranked() {
                            Standing::Strong
                        } else if jumps(text, ranker.needle()) > 1 {
                            Standing::Scattered
                        } else if ranker.is_strong(&ranked.score, &ranked.indices) {
                            Standing::Strong
                        } else {
                            Standing::Weak
                        };
                        (ranked, standing)
                    }
                    None if self.typos => (ranker.typo(text, boost)?, Standing::Slip),
                    None => return None,
                };
                if let Some(&fits) = self.fits.and_then(|fits| fits.get(text)) {
                    score.fits = fits;
                }
                (Some(score), indices, standing)
            }
        };
        if bare.start > 0 {
            let before = if name.is_ascii() {
                bare.start
            } else {
                name.grapheme_indices(true)
                    .take_while(|(start, _)| *start <= bare.start)
                    .count()
                    .saturating_sub(1)
            };
            indices.iter_mut().for_each(|index| *index += before);
        }
        Some(Found {
            bare,
            indices,
            score,
            standing,
        })
    }

    /// What is offered of `found`, in the order it is offered in, and what matched and is not
    /// offered, each with why.
    ///
    /// What is offered is settled before its order is, so every list is ordered once, by
    /// [`sort`](Self::sort).
    fn finish<T>(
        &self,
        found: Vec<Matched<T>>,
        order: Order,
    ) -> (Vec<Matched<T>>, Vec<(String, &'static str)>) {
        let strong = found.iter().any(|m| m.standing == Standing::Strong);
        let begins = |m: &Matched<T>| m.score.is_none_or(|score| score.prefix > 0);
        let is_exact = |m: &Matched<T>| m.score.is_some_and(|score| score.exact > 0);
        let exact = found.iter().any(is_exact);
        let mut left_out = Vec::new();
        let mut shown = Vec::with_capacity(found.len());
        for matched in found {
            match matched.standing {
                Standing::Scattered => left_out.push((matched.haystack, SCATTERED)),
                Standing::Slip if strong => left_out.push((matched.haystack, CORRECTION)),
                _ if exact && !is_exact(&matched) && !begins(&matched) => {
                    left_out.push((matched.haystack, LOOSE));
                }
                Standing::Strong | Standing::Weak | Standing::Slip => shown.push(matched),
            }
        }
        self.sort(&mut shown, order);
        (shown, left_out)
    }

    /// Put `found`, which is in the order given, in `order`. Every sort here is stable.
    fn sort<T>(&self, found: &mut [Matched<T>], order: Order) {
        let smart = self.options.sort == CompletionSort::Smart;
        let as_given = order == Order::RankedThenGiven && smart;
        match &self.mode {
            _ if order == Order::Given => {}
            Mode::Prefix { needle, .. } if as_given && needle.is_empty() => {}
            Mode::Prefix { needle, typed } => {
                if self.options.case_sensitive {
                    found.sort_by(|a, b| a.haystack.cmp(&b.haystack));
                } else {
                    // Of names that differ only in case, the one that begins as typed comes first.
                    found.sort_by_cached_key(|m| {
                        let folded = m.haystack.to_folded_case();
                        (folded, !m.haystack.starts_with(typed), m.haystack.clone())
                    });
                }
                let is_version = |m: &Matched<T>| is_version_like(&m.haystack);
                // While nothing is typed a version among names is a name.
                if smart && (!needle.is_empty() || found.iter().all(is_version)) {
                    found.sort_by(|a, b| match (is_version(a), is_version(b)) {
                        (true, true) => natural_version_cmp(&a.haystack, &b.haystack),
                        (a, b) => b.cmp(&a),
                    });
                }
            }
            Mode::Fuzzy(_) if !smart => found.sort_by(|a, b| a.haystack.cmp(&b.haystack)),
            Mode::Fuzzy(ranker) => found.sort_by(|a, b| {
                b.total().cmp(&a.total()).then_with(|| {
                    if !ranker.is_unranked() {
                        tie_break(&a.haystack, &b.haystack)
                    } else if as_given {
                        Ordering::Equal
                    } else {
                        a.haystack.cmp(&b.haystack)
                    }
                })
            }),
        }
    }
}

/// Why a name that holds every letter typed is not offered.
const SCATTERED: &str = "its letters are scattered through the name";
/// Why a name that what was typed is only a part of is not offered.
const LOOSE: &str = "what was typed is a name itself, and this one does not begin with it";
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
    /// How a name fits where it is offered, as [`Score::fits`]; one that isn't here just does.
    pub(crate) fits: HashMap<String, i32>,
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
            fits: HashMap::new(),
            literal: false,
        }
    }
}

impl<T> Candidates<T> {
    pub(crate) fn push_as(&mut self, haystack: impl Into<String>, item: T) {
        self.items.push((haystack.into(), item));
    }

    /// The items that match what was typed, in the order they are offered in. An item whose own
    /// text does not match is read by what `describe` says of it where the options ask for that,
    /// and has no matched letters to show.
    fn matched(
        self,
        ctx: &Context,
        describe: impl Fn(&T) -> Option<String>,
        trace: Option<&Trace>,
    ) -> Vec<Matched<T>> {
        let options = self.options.unwrap_or(ctx.options);
        let needle = self.needle.unwrap_or_else(|| ctx.prefix_str().into_owned());
        // What a boost reads outlives the matcher that asks for it.
        let (head, cwd);
        let mut matcher = if self.literal {
            NuMatcher::literal(&needle, options)
        } else {
            NuMatcher::new(&needle, options)
        };
        matcher.typos = self.typos;
        matcher.fits = Some(&self.fits);
        if let (Some(kind), Some(usage)) = (self.used, &ctx.usage) {
            head = ctx.command_head();
            cwd = (ctx.working_set.permanent_state)
                .cwd_as_string(Some(&ctx.stack))
                .ok();
            let asking = Asking {
                head: head.as_deref(),
                cwd: cwd.as_deref(),
                beneath: self.beneath.as_deref(),
                nothing_typed: needle.trim_matches(QUOTES).is_empty(),
                now: unix_now(),
            };
            matcher.boost = Some(Box::new(move |name| usage.boost(kind, name, &asking)));
        }

        let mut matched = Vec::new();
        for (haystack, item) in self.items {
            if let Some(found) = matcher.find(&haystack) {
                matched.push(Matched::new(item, haystack, found));
                continue;
            }
            if options.match_description
                && let Some(description) = describe(&item)
                && let Some(found) = matcher.find(&description)
            {
                matched.push(Matched {
                    indices: Vec::new(),
                    ..Matched::new(item, description, found)
                });
                continue;
            }
            if let Some(trace) = trace {
                let narrowed = CompletionOptions {
                    sort: ctx.options.sort,
                    ..options
                };
                let reason = if narrowed != ctx.options {
                    "filtered by the completer's options".to_owned()
                } else {
                    format!("no match for {:?}", needle.trim_matches(QUOTES))
                };
                trace.dropped(None, haystack, reason);
            }
        }
        let (matched, left_out) = matcher.finish(matched, self.order);
        if let Some(trace) = trace {
            for (text, why) in left_out {
                trace.dropped(None, text, why);
            }
        }
        matched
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
            .matched(
                ctx,
                |item| item.suggestion.description.clone(),
                ctx.trace.as_ref(),
            )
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
                    && !needle[h.len()..].contains(char::is_whitespace)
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

#[derive(Clone, Copy, Debug, PartialEq)]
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

    use super::{
        Boost, CompletionOptions, CompletionSort, MatchAlgorithm, Matched, NuMatcher, Order, jumps,
    };

    const FUZZY: CompletionOptions = CompletionOptions {
        case_sensitive: false,
        match_algorithm: MatchAlgorithm::Fuzzy,
        sort: CompletionSort::Smart,
        match_description: false,
    };
    const PREFIX: CompletionOptions = CompletionOptions {
        match_algorithm: MatchAlgorithm::Prefix,
        ..FUZZY
    };

    fn offered<'n>(
        mut matcher: NuMatcher,
        order: Order,
        names: &[&'n str],
    ) -> Vec<Matched<&'n str>> {
        let found = names
            .iter()
            .filter_map(|&name| Some(Matched::new(name, name.into(), matcher.find(name)?)))
            .collect();
        matcher.finish(found, order).0
    }

    fn names<'n>(
        needle: &str,
        options: CompletionOptions,
        order: Order,
        names: &[&'n str],
    ) -> Vec<&'n str> {
        let found = offered(NuMatcher::new(needle, options), order, names);
        found.into_iter().map(|m| m.item).collect()
    }

    /// Each order holds whether what was typed matches well (`fi`), only by scattered letters
    /// or a typo of `group`, or is nothing. The two lists are given in no order of their own.
    #[rstest]
    #[case::given(FUZZY, Order::Given, ["file10 file1", "group-by group", "b a"])]
    #[case::given_by_prefix(PREFIX, Order::Given, ["file10 file1", "", "b a"])]
    #[case::ranked(FUZZY, Order::Ranked, ["file1 file10", "group group-by", "a b"])]
    #[case::ranked_then_given(FUZZY, Order::RankedThenGiven, ["file1 file10", "group group-by", "b a"])]
    #[case::alphabetical(
        CompletionOptions { sort: CompletionSort::Alphabetical, ..FUZZY },
        Order::Ranked,
        ["file1 file10", "group group-by", "a b"]
    )]
    fn an_order_holds_however_what_was_typed_matches(
        #[case] options: CompletionOptions,
        #[case] order: Order,
        #[case] expected: [&str; 3],
    ) {
        let asked = [
            ("fi", ["file10", "file1"]),
            ("gruop", ["group-by", "group"]), // spellchecker:disable-line
            ("", ["b", "a"]),
        ];
        for ((needle, given), expected) in asked.into_iter().zip(expected) {
            let found = names(needle, options, order, &given).join(" ");
            assert_eq!(found, expected, "{needle:?}");
        }
    }

    #[rstest]
    #[case("ab", &["abcd", "abc", "abcde"], &["abc", "abcd", "abcde"])]
    #[case("-", &["-h", "--mod", "--help"], &["--help", "--mod", "-h"])]
    #[case("a", &["a1", "A1"], &["a1", "A1"])]
    // Letters scattered through a name, as these are, do not read as meant.
    #[case("cd cr", &["commandline get-cursor", "commandline set-cursor", "cd"], &[])]
    #[case("mplxt", &["example text"], &[])]
    #[case("ext", &["example text"], &["example text"])]
    #[case(
        "git ch",
        &["git add", "git branch", "git checkout", "git cherry", "git cherry-pick", "git commit"],
        &["git cherry", "git checkout", "git cherry-pick", "git branch"]
    )]
    // A correction is offered where nothing matches well, and only there.
    #[case("gruop", &["grxuxoxp", "group-by", "grep"], &["group-by"])] // spellchecker:disable-line
    #[case("grou", &["group", "gruo"], &["group"])] // spellchecker:disable-line
    fn the_best_match_is_offered_first(
        #[case] needle: &str,
        #[case] given: &[&str],
        #[case] expected: &[&str],
    ) {
        assert_eq!(names(needle, FUZZY, Order::Ranked, given), expected);
    }

    #[test]
    fn what_was_used_is_offered_before_a_shorter_name() {
        let matcher = NuMatcher {
            boost: Some(Box::new(|name| Boost {
                used: if name == "build" { 50 } else { 0 },
                git: 0,
            })),
            ..NuMatcher::new("b", FUZZY)
        };
        let found = offered(matcher, Order::Ranked, &["bench", "build", "bin"]);
        let found: Vec<_> = found.into_iter().map(|m| m.item).collect();
        assert_eq!(found, ["build", "bin", "bench"]);
    }

    /// The letters a menu marks are counted in graphemes of the name as it is written, with
    /// its quotes.
    #[rstest]
    #[case(PREFIX, "STRASSE", "Straße", &[0, 1, 2, 3, 4, 5])]
    #[case(PREFIX, "ss", "ß", &[0])]
    #[case(PREFIX, "i", "İx", &[0])]
    #[case(PREFIX, "a\r\nb", "a\r\nb", &[0, 1, 2])]
    #[case(PREFIX, "A\r\nB", "'a\r\nb'", &[1, 2, 3])]
    #[case(PREFIX, "k", "Kx", &[0])]
    #[case(PREFIX, "ι", "ΐx", &[0])]
    #[case(FUZZY, "z", "e\u{301}z", &[1])]
    #[case(FUZZY, "z", "\"e\u{301}z\"", &[2])]
    #[case(FUZZY, "x", "\"\u{301}x\"", &[1])]
    #[case(FUZZY, "b", "\"a\r\nb\"", &[3])]
    #[case(FUZZY, "fob", "foo bar", &[0, 1, 4])]
    #[case(FUZZY, "'love it' ", "'i love it' so", &[3, 4, 5, 6, 7, 8, 9, 10, 11])]
    fn matched_letters_are_graphemes_of_the_name_as_written(
        #[case] options: CompletionOptions,
        #[case] needle: &str,
        #[case] name: &str,
        #[case] expected: &[usize],
    ) {
        let found = NuMatcher::new(needle, options).find(name).expect(name);
        assert_eq!(found.indices, expected);
    }

    // spellchecker:off
    #[rstest]
    #[case("select", "sel", 0)]
    #[case("git-commit-msg", "gcm", 0)]
    #[case("tui select", "selec", 0)]
    #[case("scselect", "selec", 1)]
    #[case("swift-package-collection", "selec", 2)]
    // spellchecker:on
    fn a_jump_is_a_letter_found_inside_a_word(
        #[case] name: &str,
        #[case] needle: &str,
        #[case] expected: usize,
    ) {
        assert_eq!(jumps(name, needle), expected);
    }

    /// Of names that differ only in case, the one that begins as typed comes first (#20053).
    #[test]
    fn a_name_in_the_case_typed_comes_first() {
        let found = names("test-t", PREFIX, Order::Ranked, &["test-Test", "test-test"]);
        assert_eq!(found, ["test-test", "test-Test"]);
    }
}
