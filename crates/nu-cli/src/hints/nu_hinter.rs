//! The REPL's history hint: fish-style ghost text taken from a history line that starts with what
//! was typed, skipping lines that name a path which no longer exists.
//!
//! [`NuHinter`] replaces reedline's `CwdAwareHinter`, which offers the newest matching line even
//! when `cd crosspoint-reader` can no longer work because the directory is gone.

use super::external_hinter::first_hint_token;
use crate::completions::{
    CompletionEngine, SemanticSuggestion, catch_completion_panic, host::LatestSlot,
};
use log::debug;
use nu_ansi_term::Style;
use nu_engine::glob_from;
use nu_parser::{TokenContents, lex, lex_with_delimiter_pairs, parse};
use nu_path::expand_path_with;
use nu_protocol::{
    Completion, NuGlob, PathArg, Signals, Spanned, SuggestionKind,
    ast::{Argument, Block, Call, Expr, Expression, Pipeline, Traverse},
    engine::{EngineState, Stack, StateWorkingSet},
};
use reedline::{
    Hinter, History, HistoryItem, ReedlineError, ReedlineErrorVariants, RepaintSignal, SearchQuery,
};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fs,
    ops::{ControlFlow, Range},
    path::Path,
    sync::{Arc, Mutex},
};

const CANDIDATE_LIMIT: usize = 64;
const VALIDATION_BUDGET: usize = 16;
const GLOB_SCAN_LIMIT: usize = 64;
const VERDICT_CAPACITY: usize = 1024;

type RealityKey = (String, usize, String);

#[derive(Debug, Default)]
struct Slice(Vec<HistoryItem>);

impl Slice {
    fn narrow(&self, prefix: &str) -> Option<Slice> {
        let kept: Vec<_> = self
            .0
            .iter()
            .filter(|item| item.command_line.starts_with(prefix))
            .cloned()
            .collect();
        (self.0.len() < CANDIDATE_LIMIT || kept.len() >= CANDIDATE_LIMIT).then_some(Slice(kept))
    }
}

#[derive(Debug)]
struct Candidates {
    prefix: String,
    cwd: String,
    history_len: i64,
    recent: Slice,
    in_cwd: Slice,
}

impl Candidates {
    fn fetch(history: &dyn History, prefix: &str, cwd: &str, history_len: i64) -> Self {
        let session = history.session();
        let search = |mut query: SearchQuery| {
            query.limit = Some(CANDIDATE_LIMIT as i64);
            match history.search(query) {
                Ok(mut items) => {
                    items.truncate(CANDIDATE_LIMIT);
                    items
                }
                Err(ReedlineError(ReedlineErrorVariants::HistoryFeatureUnsupported { .. })) => {
                    Vec::new()
                }
                Err(err) => {
                    debug!("history hint: searching history failed: {err}");
                    Vec::new()
                }
            }
        };
        let by_cwd = SearchQuery::last_with_prefix_and_cwd(prefix.into(), cwd.into(), session);
        Self {
            prefix: prefix.to_owned(),
            cwd: cwd.to_owned(),
            history_len,
            recent: Slice(search(SearchQuery::last_with_prefix(
                prefix.to_owned(),
                session,
            ))),
            in_cwd: Slice(search(by_cwd)),
        }
    }

    fn narrowable(&self, line: &str, cwd: &str, history_len: i64) -> bool {
        self.history_len == history_len && self.cwd == cwd && line.starts_with(&self.prefix)
    }

    fn ranked(&self, line: &str) -> Option<Vec<String>> {
        Some(rank(
            &self.recent.narrow(line)?.0,
            &self.in_cwd.narrow(line)?.0,
            &self.cwd,
        ))
    }
}

#[derive(Default)]
struct Stats {
    in_cwd: bool,
    outcome: u8,
    runs: usize,
    newest: i64,
}

/// The distinct lines of `recent` and `in_cwd`, best first: run in `cwd`, then successful, then
/// most often run, then newest.
fn rank(recent: &[HistoryItem], in_cwd: &[HistoryItem], cwd: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut stats: HashMap<&str, Stats> = HashMap::new();
    for item in recent.iter().chain(in_cwd) {
        if item.id.is_some_and(|id| !seen.insert(id)) {
            continue;
        }
        let outcome = match item.exit_status {
            Some(0) => 2,
            None => 1,
            Some(_) => 0,
        };
        let entry = stats.entry(&item.command_line).or_default();
        entry.in_cwd |= item.cwd.as_deref() == Some(cwd);
        entry.outcome = entry.outcome.max(outcome);
        entry.runs += 1;
        entry.newest = entry.newest.max(item.id.map_or(-1, |id| id.0));
    }

    let mut lines: Vec<_> = stats.into_iter().collect();
    lines.sort_by_cached_key(|(line, s)| {
        let first_seen = recent
            .iter()
            .position(|i| i.command_line == *line)
            .unwrap_or(usize::MAX);
        (
            Reverse(s.in_cwd),
            Reverse(s.outcome),
            Reverse(s.runs),
            Reverse(s.newest),
            first_seen,
        )
    });
    lines.into_iter().map(|(line, _)| line.to_owned()).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reality {
    Checking,
    Real,
    Gone,
}

#[derive(Clone)]
struct CandidateInfo {
    valid_paths: bool,
    closed_spans: Vec<Range<usize>>,
}

impl CandidateInfo {
    fn takes_closed_values(&self, at: usize) -> bool {
        self.closed_spans
            .iter()
            .any(|span| span.contains(&at) || span.end == at)
    }

    /// The word after the first `typed` bytes of `line` that the completers are asked about,
    /// when it takes one of a closed set of values, and the key what they said is kept under.
    fn asked(&self, line: &str, typed: usize, cwd: &str) -> Option<(Range<usize>, RealityKey)> {
        let word = next_word(line, typed).filter(|w| self.takes_closed_values(w.start))?;
        let key = (line.to_owned(), word.start, cwd.to_owned());
        Some((word, key))
    }
}

struct CheckingGuard {
    realities: Arc<Mutex<HashMap<RealityKey, Reality>>>,
    key: Option<RealityKey>,
}

impl CheckingGuard {
    fn finish(mut self, reality: Reality) {
        if let (Some(key), Ok(mut realities)) = (self.key.take(), self.realities.lock()) {
            realities.insert(key, reality);
        }
    }
}

impl Drop for CheckingGuard {
    fn drop(&mut self) {
        if let (Some(key), Ok(mut realities)) = (self.key.take(), self.realities.lock())
            && realities.get(&key) == Some(&Reality::Checking)
        {
            realities.remove(&key);
        }
    }
}

struct Askable {
    stack: Arc<Stack>,
    repaint: RepaintSignal,
}

/// A history hint that skips lines naming paths which do not exist.
pub struct NuHinter {
    engine_state: Arc<EngineState>,
    style: Style,
    hint: String,
    shown_line: Option<String>,
    history_len: Option<i64>,
    cache: Option<Candidates>,
    verdicts: HashMap<(String, String), CandidateInfo>,
    askable: Option<Askable>,
    queue: LatestSlot,
    realities: Arc<Mutex<HashMap<RealityKey, Reality>>>,
}

impl NuHinter {
    /// A hinter that parses candidates with the commands of `engine_state`.
    pub fn new(engine_state: Arc<EngineState>, style: Style) -> Self {
        Self {
            engine_state,
            style,
            hint: String::new(),
            shown_line: None,
            history_len: None,
            cache: None,
            verdicts: HashMap::new(),
            askable: None,
            queue: LatestSlot::new("history hint"),
            realities: Arc::default(),
        }
    }

    /// Lets the hinter ask the completers of `stack` whether the next word of a line is still
    /// real, and ask for a paint through `repaint` once they have said.
    #[must_use]
    pub fn with_completers(mut self, stack: Arc<Stack>, repaint: RepaintSignal) -> Self {
        self.askable = Some(Askable { stack, repaint });
        self
    }

    fn candidate_info(&mut self, line: &str, cwd: &str) -> CandidateInfo {
        let key = (line.to_owned(), cwd.to_owned());
        if let Some(info) = self.verdicts.get(&key) {
            return info.clone();
        }
        let (missing, closed_spans) = inspect_candidate(&self.engine_state, line, Path::new(cwd));
        if let Some(path) = &missing {
            debug!("history hint: skipping {line:?}: {path}");
        }
        let info = CandidateInfo {
            valid_paths: missing.is_none(),
            closed_spans,
        };
        if self.verdicts.len() >= VERDICT_CAPACITY {
            self.verdicts.clear();
        }
        self.verdicts.insert(key, info.clone());
        info
    }

    fn reality(&self, info: &CandidateInfo, line: &str, typed: usize, cwd: &str) -> Reality {
        let Some(askable) = &self.askable else {
            return Reality::Real;
        };
        let Some((word, key)) = info.asked(line, typed, cwd) else {
            return Reality::Real;
        };
        let Ok(mut realities) = self.realities.lock() else {
            return Reality::Real;
        };
        if let Some(&reality) = realities.get(&key) {
            return reality;
        }
        realities.insert(key.clone(), Reality::Checking);
        drop(realities);

        let guard = CheckingGuard {
            realities: Arc::clone(&self.realities),
            key: Some(key),
        };
        let (engine_state, stack) = (Arc::clone(&self.engine_state), Arc::clone(&askable.stack));
        let (repaint, line) = (askable.repaint.clone(), line.to_owned());
        self.queue.submit(move || {
            let reality = catch_completion_panic(|| {
                Ok::<_, nu_protocol::ShellError>(ask_completer(&engine_state, &stack, &line, word))
            })
            .ok()
            .and_then(Result::ok)
            .unwrap_or(Reality::Real);
            guard.finish(reality);
            repaint.request_repaint();
        });
        Reality::Checking
    }

    fn cached_real(&mut self, line: &str, typed: usize, cwd: &str) -> bool {
        let info = self.candidate_info(line, cwd);
        if !info.valid_paths || self.askable.is_none() {
            return info.valid_paths;
        }
        let Some((_, key)) = info.asked(line, typed, cwd) else {
            return true;
        };
        self.realities
            .lock()
            .ok()
            .is_some_and(|map| map.get(&key) == Some(&Reality::Real))
    }

    fn steady_fallback(&mut self, prefix: &str, cwd: &str) -> String {
        let Some(prev) = self
            .shown_line
            .clone()
            .filter(|prev| prev.len() > prefix.len() && prev.starts_with(prefix))
        else {
            return String::new();
        };
        if self.cached_real(&prev, prefix.len(), cwd) {
            prev[prefix.len()..].to_owned()
        } else {
            String::new()
        }
    }

    fn candidates(&mut self, history: &dyn History, line: &str, cwd: &str) -> Vec<String> {
        let history_len = *self
            .history_len
            .get_or_insert_with(|| history.count_all().unwrap_or(-1));
        if let Some(cache) = &self.cache
            && cache.narrowable(line, cwd, history_len)
            && let Some(ranked) = cache.ranked(line)
        {
            return ranked;
        }
        let fresh = Candidates::fetch(history, line, cwd, history_len);
        let ranked = fresh.ranked(line).unwrap_or_default();
        self.cache = Some(fresh);
        ranked
    }

    fn find_hint(&mut self, history: &dyn History, line: &str, cwd: &str) -> String {
        if line.is_empty() {
            self.history_len = None;
            self.cache = None;
            self.shown_line = None;
            return String::new();
        }
        let mut budget = VALIDATION_BUDGET;
        for candidate in self.candidates(history, line, cwd) {
            let Some(rest) = candidate.get(line.len()..).filter(|r| !r.is_empty()) else {
                continue;
            };
            if budget == 0 {
                break;
            }
            budget -= 1;
            let info = self.candidate_info(&candidate, cwd);
            if info.valid_paths {
                match self.reality(&info, &candidate, line.len(), cwd) {
                    Reality::Real => {
                        let out = rest.to_owned();
                        self.shown_line = Some(candidate);
                        return out;
                    }
                    Reality::Gone => continue,
                    Reality::Checking => return self.steady_fallback(line, cwd),
                }
            }
        }
        self.shown_line = None;
        String::new()
    }
}

impl Hinter for NuHinter {
    fn handle(
        &mut self,
        line: &str,
        pos: usize,
        history: &dyn History,
        use_ansi_coloring: bool,
        cwd: &str,
    ) -> String {
        let prefix = &line[..line.floor_char_boundary(pos.min(line.len()))];
        self.hint = self.find_hint(history, prefix, cwd);
        if use_ansi_coloring && !self.hint.is_empty() {
            self.style.paint(&self.hint).to_string()
        } else {
            self.hint.clone()
        }
    }

    fn complete_hint(&self) -> String {
        self.hint.clone()
    }
    fn next_hint_token(&self) -> String {
        first_hint_token(&self.hint)
    }
    fn continues_text_before_cursor(&self) -> bool {
        true
    }
}

fn next_word(line: &str, typed: usize) -> Option<Range<usize>> {
    let (_, _, pairs) = lex_with_delimiter_pairs(line.as_bytes(), 0, &[], &[], true);
    let bracket_pairs: Vec<(usize, usize)> = pairs
        .into_iter()
        .filter(|&(open, _)| matches!(line.as_bytes().get(open), Some(b'(' | b'[' | b'{')))
        .collect();
    let (start, end) = bracket_pairs
        .iter()
        .copied()
        .filter(|&(open, close)| open < typed && typed <= close)
        .min_by_key(|&(open, close)| close - open)
        .map_or((0, line.len()), |(open, close)| (open + 1, close));

    let (tokens, _) = lex(&line.as_bytes()[start..end], start, &[], b"|;", true);
    for token in tokens {
        if token.contents != TokenContents::Item || token.span.end <= typed {
            continue;
        }
        let word_end = bracket_pairs
            .iter()
            .filter_map(|&(open, _)| {
                (token.span.start < open && open < token.span.end).then_some(open)
            })
            .min()
            .unwrap_or(token.span.end);
        if word_end <= typed {
            continue;
        }
        let slice = &line[token.span.start..word_end];
        if !slice.is_empty() && !slice.starts_with(['-', '(', '[', '{']) {
            return Some(token.span.start..word_end);
        }
    }
    None
}

fn ask_completer(
    engine_state: &EngineState,
    stack: &Stack,
    line: &str,
    word: Range<usize>,
) -> Reality {
    let engine = CompletionEngine::new(engine_state, stack);
    let written = line[word.clone()].trim_matches(['\'', '"', '`']);
    let is_it =
        |item: &SemanticSuggestion| item.suggestion.value.trim_matches(['\'', '"', '`']) == written;
    if engine
        .fetch_completions_at(&line[..word.end], word.end)
        .iter()
        .any(is_it)
    {
        return Reality::Real;
    }
    let all = engine.fetch_completions_at(&line[..word.start], word.start);
    let closed = !all.is_empty()
        && all
            .iter()
            .all(|i| matches!(i.detail.kind, None | Some(SuggestionKind::Value(_))));
    if closed { Reality::Gone } else { Reality::Real }
}

/// Parse `line` once (skipping disk module loads) to extract any missing required path across
/// statements and the argument byte ranges of calls with closed/custom completers.
fn inspect_candidate(
    engine_state: &EngineState,
    line: &str,
    cwd: &Path,
) -> (Option<String>, Vec<Range<usize>>) {
    let mut working_set = StateWorkingSet::new(engine_state);
    working_set.skip_module_load = true;
    let offset = working_set.next_span_start();
    let block = parse(&mut working_set, None, line.as_bytes(), false);

    let missing = find_missing_path(&working_set, &block, cwd);
    let mut closed_spans = Vec::new();
    let is_custom =
        |comp: Option<&Completion>| comp.is_some_and(|c| !matches!(c, Completion::Builtin(_)));
    block.flat_map(
        &working_set,
        &|expr: &Expression| match &expr.expr {
            Expr::Call(call) => {
                let sig = working_set.get_decl(call.decl_id).signature();
                let pos = sig
                    .required_positional
                    .iter()
                    .chain(&sig.optional_positional)
                    .chain(&sig.rest_positional);
                let has_custom = sig.complete.is_some()
                    || pos.into_iter().any(|a| is_custom(a.completion.as_ref()))
                    || sig.named.iter().any(|f| is_custom(f.completion.as_ref()));
                if has_custom {
                    let start = call.head.end.saturating_sub(offset).min(line.len());
                    let end = call.span().end.saturating_sub(offset).min(line.len());
                    std::iter::once(start..end).collect()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        },
        &mut closed_spans,
    );
    (missing, closed_spans)
}

fn find_missing_path(working_set: &StateWorkingSet, block: &Block, cwd: &Path) -> Option<String> {
    for pipeline in &block.pipelines {
        for element in &pipeline.elements {
            let found = element
                .expr
                .find_map(working_set, &|expr: &Expression| match &expr.expr {
                    Expr::Call(call) => match missing_in_call(working_set, call, cwd) {
                        Some(missing) => ControlFlow::Break(Some(missing)),
                        None => ControlFlow::Continue(()),
                    },
                    _ => ControlFlow::Continue(()),
                });
            if found.is_some() {
                return found;
            }
        }
        if pipeline_alters_fs_or_cwd(working_set, pipeline) {
            break;
        }
    }
    None
}

/// True if `pipeline` may create filesystem entries or mutate `PWD` so later `;`-separated
/// statements (`mkdir out; cd out`) depend on its runtime side effects.
fn pipeline_alters_fs_or_cwd(working_set: &StateWorkingSet, pipeline: &Pipeline) -> bool {
    const FS_OR_CWD_BUILTINS: &[&str] = &[
        "cd",
        "cp",
        "mkdir",
        "mv",
        "overlay use",
        "rm",
        "save",
        "source-env",
        "touch",
        "ucp",
        "umv",
    ];
    pipeline.elements.iter().any(|element| {
        element.redirection.is_some()
            || element
                .expr
                .find_map(working_set, &|expr: &Expression| {
                    let alters = match &expr.expr {
                        Expr::ExternalCall(..) => true,
                        Expr::Call(call) => {
                            let decl = working_set.get_decl(call.decl_id);
                            decl.block_id().is_some() || FS_OR_CWD_BUILTINS.contains(&decl.name())
                        }
                        _ => false,
                    };
                    if alters {
                        ControlFlow::Break(Some(()))
                    } else {
                        ControlFlow::Continue(())
                    }
                })
                .is_some()
    })
}

fn missing_in_call(working_set: &StateWorkingSet, call: &Call, cwd: &Path) -> Option<String> {
    let sig = working_set.get_decl(call.decl_id).signature();
    let req = |c: Option<&Completion>| match c {
        Some(Completion::Builtin(b)) => b.required_path(),
        _ => None,
    };
    let fixed = sig.required_positional.len() + sig.optional_positional.len();
    let positionals = call
        .arguments
        .iter()
        .filter(|a| matches!(a, Argument::Positional(_) | Argument::Unknown(_)))
        .count();
    let spreads = call
        .arguments
        .iter()
        .any(|a| matches!(a, Argument::Spread(_)));

    let mut index = 0;
    for argument in &call.arguments {
        let (expr, required) = match argument {
            Argument::Positional(expr) | Argument::Unknown(expr) => {
                index += 1;
                let r = sig
                    .get_positional(index - 1)
                    .and_then(|p| req(p.completion.as_ref()))
                    .filter(|r| {
                        !(*r == PathArg::SourcesThenTarget
                            && index > fixed
                            && (index == positionals || spreads))
                    });
                (expr, r)
            }
            Argument::Named((long, short, Some(expr))) => {
                let flag = if long.item.is_empty() {
                    short
                        .as_ref()
                        .and_then(|s| sig.get_short_flag(s.item.chars().next()?))
                } else {
                    sig.get_long_flag(&long.item)
                };
                (expr, flag.and_then(|f| req(f.completion.as_ref())))
            }
            Argument::Named(_) | Argument::Spread(_) => continue,
        };
        if let Some(required) = required
            && !exists_as_required(expr, required, cwd)
        {
            let text = String::from_utf8_lossy(working_set.get_span_contents(expr.span));
            let cmd = working_set.get_decl(call.decl_id).name();
            return Some(format!("`{text}` of `{cmd}` does not exist"));
        }
    }
    None
}

fn exists_as_required(expr: &Expression, required: PathArg, cwd: &Path) -> bool {
    let satisfies = |path: &Path| {
        if required.directories() {
            path.is_dir()
        } else {
            fs::symlink_metadata(path).is_ok()
        }
    };
    let glob = match &expr.expr {
        Expr::Filepath(path, no_expand) | Expr::Directory(path, no_expand) => {
            return path.is_empty()
                || path == "-"
                || satisfies(&expand_path_with(path, cwd, !*no_expand));
        }
        Expr::GlobPattern(p, no_expand) if !p.is_empty() => {
            if *no_expand {
                NuGlob::DoNotExpand(p.clone())
            } else {
                NuGlob::Expand(p.clone())
            }
        }
        Expr::String(t) | Expr::RawString(t) if !t.is_empty() && t != "-" => {
            NuGlob::DoNotExpand(t.clone())
        }
        _ => return true,
    };
    let pattern = Spanned {
        item: glob,
        span: expr.span,
    };
    glob_from(&pattern, cwd, expr.span, None, Signals::empty()).is_ok_and(|(_, matches)| {
        matches
            .take(GLOB_SCAN_LIMIT)
            .filter_map(Result::ok)
            .any(|p| satisfies(&p))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reedline::FileBackedHistory;

    fn history_with(lines: &[&str]) -> FileBackedHistory {
        let mut history = FileBackedHistory::default();
        for line in lines {
            history
                .save(HistoryItem::from_command_line(*line))
                .expect("save history item");
        }
        history
    }

    #[test]
    fn next_word_handles_quoted_spaces_flags_and_closing_delimiters() {
        assert_eq!(next_word(r#"cd "my folder""#, 3), Some(3..14));
        assert_eq!(next_word(r#"cd "my folder""#, 7), Some(3..14));
        assert_eq!(next_word("tool --force feature", 5), Some(13..20));
        assert_eq!(next_word("foo(bar)", 1), Some(0..3));
        assert_eq!(next_word("foo(bar)", 4), Some(4..7));
        assert_eq!(next_word("echo (tool --force feature)", 11), Some(19..26));
        assert_eq!(next_word("tool feature | str trim", 5), Some(5..12));
        assert_eq!(next_word("tool feature; ls", 5), Some(5..12));
    }

    #[test]
    fn handle_slices_to_cursor_pos_and_multi_pipeline_checks_missing_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir(dir.path().join("real_dir")).expect("create real_dir");
        let cwd = dir.path().to_string_lossy().into_owned();

        let default_ctx = nu_cmd_lang::create_default_context();
        let engine = Arc::new(nu_command::add_shell_command_context(default_ctx));
        let mut hinter = NuHinter::new(engine, Style::new());
        let hist = history_with(&[
            "(gstat).branch",
            "let x = 1; cd real_dir",
            "let x = 1; cd deleted_dir",
            "mkdir out; cd out",
        ]);

        assert_eq!(hinter.handle("(gs)", 3, &hist, false, &cwd), "tat).branch");
        assert_eq!(
            hinter.handle("let x = 1; cd ", 14, &hist, false, &cwd),
            "real_dir"
        );
        assert_eq!(
            hinter.handle("mkdir", 5, &hist, false, &cwd),
            " out; cd out"
        );
    }

    #[test]
    fn checking_guard_clears_superseded_entry_and_keeps_verified_hint_steady() {
        let realities: Arc<Mutex<HashMap<RealityKey, Reality>>> = Arc::default();
        let key = ("tool maybe".to_owned(), 5, "/tmp".to_owned());
        realities
            .lock()
            .unwrap()
            .insert(key.clone(), Reality::Checking);
        drop(CheckingGuard {
            realities: Arc::clone(&realities),
            key: Some(key.clone()),
        });
        assert!(!realities.lock().unwrap().contains_key(&key));

        let default_ctx = nu_cmd_lang::create_default_context();
        let mut engine = nu_command::add_shell_command_context(default_ctx);
        let mut ws = StateWorkingSet::new(&engine);
        let src = b"def branches [] { [feature] }\ndef tool [b: string@branches] {}";
        let _ = parse(&mut ws, None, src, false);
        engine.merge_delta(ws.render()).expect("merge");

        let repaint = reedline::Reedline::create().repaint_signal();
        let mut hinter = NuHinter::new(Arc::new(engine), Style::new())
            .with_completers(Arc::new(Stack::new()), repaint);
        {
            let mut map = hinter.realities.lock().unwrap();
            map.insert(("tool feature".into(), 5, "/tmp".into()), Reality::Real);
            map.insert(
                ("tool f_pending".into(), 5, "/tmp".into()),
                Reality::Checking,
            );
        }

        let hist = history_with(&["tool feature", "tool f_pending"]);
        hinter.shown_line = Some("tool feature".into());
        assert_eq!(hinter.handle("tool f", 6, &hist, false, "/tmp"), "eature");
    }
}
