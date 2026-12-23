//! The REPL's history hint: fish-style ghost text taken from a history line that starts with what
//! was typed, skipping lines that name a path which no longer exists.
//!
//! [`NuHinter`] replaces reedline's `CwdAwareHinter`, which offers the newest matching line even
//! when `cd crosspoint-reader` can no longer work because the directory is gone.

use super::external_hinter::first_hint_token;
use crate::completions::{
    CompletionEngine, Loaded, SemanticSuggestion, catch_completion_panic,
    host::{LatestSlot, lock},
    quote::unquote,
};
use log::debug;
use nu_ansi_term::Style;
use nu_engine::glob_from;
use nu_parser::{TokenContents, lex, lex_with_delimiter_pairs, parse};
use nu_path::expand_path_with;
use nu_protocol::{
    Completion, NuGlob, PathArg, ShellError, Signals, Span, Spanned, SuggestionKind,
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

/// The history lines that start with `prefix`, newest first: any, and those run in the current
/// directory.
struct Candidates {
    prefix: String,
    recent: Vec<HistoryItem>,
    in_cwd: Vec<HistoryItem>,
}

impl Candidates {
    fn fetch(history: &dyn History, prefix: &str, cwd: &str) -> Self {
        let session = history.session();
        let search = |mut query: SearchQuery| {
            query.limit = Some(CANDIDATE_LIMIT as i64);
            let mut items = history.search(query).unwrap_or_else(|err| {
                // A history without directories can't search by one.
                let ReedlineError(kind) = &err;
                if !matches!(
                    kind,
                    ReedlineErrorVariants::HistoryFeatureUnsupported { .. }
                ) {
                    debug!("history hint: searching history failed: {err}");
                }
                Vec::new()
            });
            items.truncate(CANDIDATE_LIMIT);
            items
        };
        Self {
            prefix: prefix.to_owned(),
            recent: search(SearchQuery::last_with_prefix(prefix.into(), session)),
            in_cwd: search(SearchQuery::last_with_prefix_and_cwd(
                prefix.into(),
                cwd.into(),
                session,
            )),
        }
    }

    /// The lines that start with `line`, best first, unless the history holds more of them than
    /// were read for the shorter prefix.
    fn ranked(&self, line: &str, cwd: &str) -> Option<Vec<String>> {
        if !line.starts_with(&self.prefix) {
            return None;
        }
        let recent = narrow(&self.recent, line)?;
        Some(rank(&recent, &narrow(&self.in_cwd, line)?, cwd))
    }
}

/// Those of `items` that start with `line`, unless `items` was cut short and may lack some.
fn narrow<'a>(items: &'a [HistoryItem], line: &str) -> Option<Vec<&'a HistoryItem>> {
    let starts = items.iter().filter(|i| i.command_line.starts_with(line));
    let kept: Vec<_> = starts.collect();
    (items.len() < CANDIDATE_LIMIT || kept.len() >= CANDIDATE_LIMIT).then_some(kept)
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
fn rank(recent: &[&HistoryItem], in_cwd: &[&HistoryItem], cwd: &str) -> Vec<String> {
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

/// What a history line says of whether it can still be run.
struct Verdict {
    /// Every path it needs is there.
    has_paths: bool,
    /// The arguments of the calls with a completer of their own.
    completed: Vec<Range<usize>>,
}

/// The word of a history line that a completer is asked about: the line, and where it starts.
type Word = (String, usize);

/// The completers of the shell, asked in the background whether a word is still one they give.
struct Completers {
    stack: Arc<Stack>,
    repaint: RepaintSignal,
    slot: LatestSlot,
    asked: Option<Word>,
    /// Whether each word asked about can still be meant.
    said: Arc<Mutex<HashMap<Word, bool>>>,
}

impl Completers {
    /// Whether the word at `range` of `line` can still be meant, or `None` until that is known.
    fn say(&self, line: &str, range: &Range<usize>) -> Option<bool> {
        let word = (line.to_owned(), range.start);
        lock(&self.said).get(&word).copied()
    }

    fn ask(&mut self, engine_state: &Arc<EngineState>, line: &str, range: Range<usize>) {
        let word = (line.to_owned(), range.start);
        if self.asked.as_ref() == Some(&word) {
            return;
        }
        self.asked = Some(word.clone());
        let (engine_state, stack) = (Arc::clone(engine_state), Arc::clone(&self.stack));
        let (said, repaint) = (Arc::clone(&self.said), self.repaint.clone());
        self.slot.submit(move || {
            let real = catch_completion_panic(|| {
                Ok::<_, ShellError>(ask_completer(&engine_state, &stack, &word.0, range))
            });
            // A completer that fails says nothing against the line.
            let real = real.ok().and_then(Result::ok).unwrap_or(true);
            lock(&said).insert(word, real);
            repaint.request_repaint();
        });
    }
}

/// A history hint that skips lines naming paths which do not exist.
pub struct NuHinter {
    engine_state: Arc<EngineState>,
    style: Style,
    hint: String,
    /// The directory that what is kept below holds for.
    cwd: String,
    candidates: Option<Candidates>,
    verdicts: HashMap<String, Verdict>,
    completers: Option<Completers>,
}

impl NuHinter {
    /// A hinter that parses candidates with the commands of `engine_state`.
    pub fn new(engine_state: Arc<EngineState>, style: Style) -> Self {
        Self {
            engine_state,
            style,
            hint: String::new(),
            cwd: String::new(),
            candidates: None,
            verdicts: HashMap::new(),
            completers: None,
        }
    }

    /// Lets the hinter ask the completers of `stack` whether the next word of a line is still
    /// real, and ask for a paint through `repaint` once they have said.
    #[must_use]
    pub fn with_completers(mut self, stack: Arc<Stack>, repaint: RepaintSignal) -> Self {
        self.completers = Some(Completers {
            stack,
            repaint,
            slot: LatestSlot::new("history hint"),
            asked: None,
            said: Arc::default(),
        });
        self
    }

    /// Whether `line` can be run again once its first `typed` bytes are typed, or `None` while
    /// a completer is asked.
    fn is_real(&mut self, line: &str, typed: usize) -> Option<bool> {
        if !self.verdicts.contains_key(line) {
            let verdict = inspect_candidate(&self.engine_state, line, Path::new(&self.cwd));
            self.verdicts.insert(line.to_owned(), verdict);
        }
        let verdict = self.verdicts.get(line)?;
        if !verdict.has_paths {
            return Some(false);
        }
        let completed = |word: &Range<usize>| {
            let mut spans = verdict.completed.iter();
            spans.any(|span| span.start <= word.start && word.start <= span.end)
        };
        let Some(completers) = &mut self.completers else {
            return Some(true);
        };
        let Some(word) = next_word(line, typed).filter(completed) else {
            return Some(true);
        };
        let said = completers.say(line, &word);
        if said.is_none() {
            completers.ask(&self.engine_state, line, word);
        }
        said
    }

    fn candidates(&mut self, history: &dyn History, line: &str) -> Vec<String> {
        let kept = self.candidates.as_ref();
        if let Some(ranked) = kept.and_then(|kept| kept.ranked(line, &self.cwd)) {
            return ranked;
        }
        let fresh = Candidates::fetch(history, line, &self.cwd);
        let ranked = fresh.ranked(line, &self.cwd).unwrap_or_default();
        self.candidates = Some(fresh);
        ranked
    }

    fn find_hint(&mut self, history: &dyn History, line: &str, cwd: &str) -> String {
        if self.cwd != cwd {
            self.cwd = cwd.to_owned();
            self.candidates = None;
            self.verdicts.clear();
            if let Some(completers) = &mut self.completers {
                completers.asked = None;
                // What is still being asked was asked for the directory left behind.
                completers.said = Arc::default();
            }
        }
        if line.is_empty() {
            self.candidates = None;
            return String::new();
        }
        let longer = |candidate: &String| candidate.len() > line.len();
        let candidates = self.candidates(history, line).into_iter().filter(longer);
        for candidate in candidates.take(VALIDATION_BUDGET) {
            match self.is_real(&candidate, line.len()) {
                Some(true) => return candidate[line.len()..].to_owned(),
                Some(false) => {}
                None => break,
            }
        }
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

/// Whether `word` of `line` is one its completers give, or one they say nothing definite of.
fn ask_completer(
    engine_state: &Arc<EngineState>,
    stack: &Stack,
    line: &str,
    word: Range<usize>,
) -> bool {
    let loaded = Loaded::over(engine_state, stack, &line[..word.end]);
    let engine = CompletionEngine::new(&loaded, stack);
    let written = unquote(&line[word.clone()]);
    let is_it = |item: &SemanticSuggestion| unquote(&item.suggestion.value) == written;
    if engine
        .fetch_completions_at(&line[..word.end], word.end)
        .iter()
        .any(is_it)
    {
        return true;
    }
    let all = engine.fetch_completions_at(&line[..word.start], word.start);
    let closed = !all.is_empty()
        && all
            .iter()
            .all(|i| matches!(i.detail.kind, None | Some(SuggestionKind::Value(_))));
    !closed
}

/// What a parse of `line` that loads no modules says of whether it can be run in `cwd`.
fn inspect_candidate(engine_state: &EngineState, line: &str, cwd: &Path) -> Verdict {
    let mut working_set = StateWorkingSet::for_editing(engine_state);
    working_set.skip_module_load = true;
    let offset = working_set.next_span_start();
    let block = parse(&mut working_set, None, line.as_bytes(), false);

    let missing = find_missing_path(&working_set, &block, cwd);
    if let Some(path) = &missing {
        debug!("history hint: skipping {line:?}: {path}");
    }
    let mut completed = Vec::new();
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
                let arguments = Span::new(call.head.end, call.span().end.max(call.head.end));
                has_custom
                    .then(|| arguments.start - offset..arguments.end - offset)
                    .into_iter()
                    .collect()
            }
            _ => Vec::new(),
        },
        &mut completed,
    );
    Verdict {
        has_paths: missing.is_none(),
        completed,
    }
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

    /// A line is hinted once its next word is known to be real, and a word whose question was put
    /// aside for another is asked about again.
    #[test]
    fn a_word_is_hinted_once_its_completer_gives_it() {
        let context = nu_cmd_lang::create_default_context();
        let mut engine = nu_command::add_shell_command_context(context);
        let mut working_set = StateWorkingSet::new(&engine);
        let source = "def branches [] { [feature fix] }\ndef tool [b: string@branches] {}";
        let _ = parse(&mut working_set, None, source.as_bytes(), false);
        let delta = working_set.render();
        engine.merge_delta(delta).expect("merge");
        let repaint = reedline::Reedline::create().repaint_signal();
        let mut hinter = NuHinter::new(Arc::new(engine), Style::new())
            .with_completers(Arc::new(Stack::new()), repaint);

        let mut hint = |ran: &[&str], typed: &str| {
            let history = history_with(ran);
            hinter.handle(typed, typed.len(), &history, false, "/tmp")
        };
        assert_eq!(hint(&["tool gone"], "too"), "l gone");
        for ran in ["tool fix", "tool gone", "tool other"] {
            assert_eq!(hint(&[ran], ""), "");
            assert_eq!(hint(&[ran], "tool "), "");
        }
        let ran = ["tool fix", "tool gone"];
        assert_eq!(hint(&ran, ""), "");
        let mut hints = (0..400).map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            hint(&ran, "tool ")
        });
        let said = hints.find(|hint| !hint.is_empty());
        assert_eq!(said.as_deref(), Some("fix"));
    }

    /// An `@interactive` completer takes the terminal, which only the line editor's own question
    /// holds: a history hint, and the engine that the language server and the commands ask, do
    /// not run it.
    #[test]
    fn an_interactive_completer_runs_only_for_the_editor() {
        use crate::completions::NuCompleter;
        let dir = tempfile::tempdir().expect("tempdir");
        let asked = dir.path().join("asked");
        let context = nu_cmd_lang::create_default_context();
        let mut engine = nu_command::add_shell_command_context(context);
        let mut working_set = StateWorkingSet::new(&engine);
        let source = format!(
            "@interactive\ndef pick [] {{ touch r#'{}'#; [prod] }}\ndef deploy [to: string@pick] {{}}",
            asked.display()
        );
        let _ = parse(&mut working_set, None, source.as_bytes(), false);
        let delta = working_set.render();
        engine.merge_delta(delta).expect("merge");
        let mut stack = Stack::new();
        let pwd = nu_protocol::Value::test_string(dir.path().display().to_string());
        stack.add_env_var("PWD".into(), pwd);
        let (engine, stack) = (Arc::new(engine), Arc::new(stack));

        let ran = |ask: &dyn Fn()| {
            let _ = fs::remove_file(&asked);
            ask();
            asked.exists()
        };
        let line = "deploy p";
        let hint = || {
            ask_completer(&engine, &stack, "deploy prod", 7..11);
        };
        let engine_asked = || {
            let loaded = Loaded::for_line(&engine, &stack, line);
            CompletionEngine::new(&loaded, &stack).fetch_completions_at(line, line.len());
        };
        let tab = || {
            NuCompleter::new(Arc::clone(&engine), Arc::clone(&stack))
                .complete_blocking(line, line.len());
        };
        assert_eq!(
            [ran(&hint), ran(&engine_asked), ran(&tab)],
            [false, false, true]
        );
    }
}
