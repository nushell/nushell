//! Tests of the REPL's history hint, [`NuHinter`].
//!
//! Each test runs a hinter against an in-memory history and a temporary directory holding
//! `dir/`, `file.txt` and `old.zip`, and compares the hint it gives to the history line it
//! should have picked. It also covers how `BuiltinCompletion::Path` completes.

use nu_ansi_term::Style;
use nu_cli::NuHinter;
use nu_protocol::{
    Span, Value,
    engine::{EngineState, Stack, StateWorkingSet},
};
use proptest::{
    collection::vec,
    sample::select,
    test_runner::{Config, TestCaseError, TestRunner},
};
use reedline::{
    CommandLineSearch, FileBackedHistory, Hinter, History, HistoryItem, HistoryItemId,
    HistorySessionId, SearchDirection, SearchQuery,
};
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tempfile::TempDir;

fn engine() -> Arc<EngineState> {
    let mut engine = nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
    let delta = StateWorkingSet::new(&engine).render();
    engine.merge_delta(delta).expect("merge_delta");
    Arc::new(engine)
}

fn playground() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir(dir.path().join("dir")).expect("mkdir");
    fs::write(dir.path().join("file.txt"), "x").expect("write");
    fs::write(dir.path().join("old.zip"), "x").expect("write");
    dir
}

fn cwd_str(dir: &TempDir) -> String {
    dir.path().to_string_lossy().into_owned()
}

/// An in-memory history that, unlike [`FileBackedHistory`], records where and how each line ran
/// and answers cwd queries. It counts how often it is asked.
#[derive(Default)]
struct RichHistory {
    items: Vec<HistoryItem>,
    searches: AtomicUsize,
    counts: AtomicUsize,
}

impl RichHistory {
    fn run(&mut self, line: &str, cwd: &str, exit_status: Option<i64>) {
        let id = HistoryItemId::new(self.items.len() as i64);
        self.items.push(HistoryItem {
            id: Some(id),
            cwd: Some(cwd.to_owned()),
            exit_status,
            ..HistoryItem::from_command_line(line)
        });
    }
}

impl History for RichHistory {
    fn save(&mut self, mut h: HistoryItem) -> reedline::Result<HistoryItem> {
        h.id = Some(HistoryItemId::new(self.items.len() as i64));
        self.items.push(h.clone());
        Ok(h)
    }

    fn load(&self, id: HistoryItemId) -> reedline::Result<HistoryItem> {
        Ok(self.items[id.0 as usize].clone())
    }

    fn count(&self, query: SearchQuery) -> reedline::Result<i64> {
        self.counts.fetch_add(1, Ordering::Relaxed);
        Ok(self.search(query)?.len() as i64)
    }

    fn search(&self, query: SearchQuery) -> reedline::Result<Vec<HistoryItem>> {
        self.searches.fetch_add(1, Ordering::Relaxed);
        let matching = self.items.iter().filter(|item| {
            let line_ok = match &query.filter.command_line {
                Some(CommandLineSearch::Prefix(prefix)) => item.command_line.starts_with(prefix),
                _ => true,
            };
            line_ok
                && query
                    .filter
                    .cwd_exact
                    .as_ref()
                    .is_none_or(|cwd| item.cwd.as_ref() == Some(cwd))
        });
        let mut found: Vec<_> = matching.cloned().collect();
        if matches!(query.direction, SearchDirection::Backward) {
            found.reverse();
        }
        found.truncate(query.limit.map_or(usize::MAX, |limit| limit as usize));
        Ok(found)
    }

    fn update(
        &mut self,
        _id: HistoryItemId,
        _updater: &dyn Fn(HistoryItem) -> HistoryItem,
    ) -> reedline::Result<()> {
        Ok(())
    }

    fn clear(&mut self) -> reedline::Result<()> {
        self.items.clear();
        Ok(())
    }

    fn delete(&mut self, _h: HistoryItemId) -> reedline::Result<()> {
        Ok(())
    }

    fn sync(&mut self) -> std::io::Result<()> {
        Ok(())
    }

    fn session(&self) -> Option<HistorySessionId> {
        None
    }
}

/// An in-memory history holding `lines`, oldest first.
fn history(lines: &[&str]) -> FileBackedHistory {
    let mut history = FileBackedHistory::new(10_000).expect("history");
    for line in lines {
        history
            .save(HistoryItem::from_command_line(*line))
            .expect("save");
    }
    history
}

fn hint_with(hinter: &mut NuHinter, history: &dyn History, line: &str, cwd: &str) -> String {
    hinter.handle(line, line.len(), history, false, cwd)
}

/// The hint for `line` after `lines` were run, in the playground.
fn hint(lines: &[&str], line: &str, dir: &TempDir) -> String {
    let mut hinter = NuHinter::new(engine(), Style::new());
    hint_with(&mut hinter, &history(lines), line, &cwd_str(dir))
}

/// An engine that also knows the commands `source` defines.
fn engine_with(source: &str) -> Arc<EngineState> {
    let mut engine = nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
    let mut working_set = StateWorkingSet::new(&engine);
    nu_parser::parse(&mut working_set, None, source.as_bytes(), false);
    assert!(working_set.parse_errors.is_empty());
    let delta = working_set.render();
    engine.merge_delta(delta).expect("merge_delta");
    Arc::new(engine)
}

/// The hint `hinter` comes to give for `line`, once its completer has said.
fn settled_hint(hinter: &mut NuHinter, history: &dyn History, line: &str, cwd: &str) -> String {
    for _ in 0..400 {
        let hint = hint_with(hinter, history, line, cwd);
        if !hint.is_empty() {
            return hint;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    String::new()
}

#[test]
fn a_word_its_completer_no_longer_knows_is_not_hinted() {
    let dir = playground();
    let engine = engine_with(
        "def branches [] { [main feature] }
         def tool [--force, target: string@branches] {}
         def free [target: string] {}",
    );
    let hinter = |engine: &Arc<EngineState>| {
        let repaint = reedline::Reedline::create().repaint_signal();
        NuHinter::new(Arc::clone(engine), Style::new())
            .with_completers(Arc::new(Stack::new()), repaint)
    };
    let cwd = cwd_str(&dir);

    // The newest line names a branch that is gone, so the older one is offered.
    let lines = history(&["tool feature", "tool gone"]);
    assert_eq!(
        settled_hint(&mut hinter(&engine), &lines, "tool ", &cwd),
        "feature"
    );
    // Part of the word typed, the rest of a word that is still there.
    let lines = history(&["tool feature", "tool fegone"]);
    assert_eq!(
        settled_hint(&mut hinter(&engine), &lines, "tool fe", &cwd),
        "ature"
    );
    // Nothing to fall back on: no hint at all.
    let lines = history(&["tool gone"]);
    assert_eq!(
        settled_hint(&mut hinter(&engine), &lines, "tool ", &cwd),
        ""
    );
    // A flag is no value, and what follows it is.
    let lines = history(&["tool --force feature", "tool --force gone"]);
    assert_eq!(
        settled_hint(&mut hinter(&engine), &lines, "tool ", &cwd),
        "--force feature"
    );
    // An argument with no completer can be anything.
    let lines = history(&["free anything"]);
    assert_eq!(
        settled_hint(&mut hinter(&engine), &lines, "free ", &cwd),
        "anything"
    );
}

#[test]
fn missing_path_is_skipped_for_an_older_valid_line() {
    let dir = playground();
    for (valid, missing, typed) in [
        ("cd dir", "cd gone", "cd "),
        ("open file.txt", "open gone.txt", "open "),
        ("rm old.zip", "rm build/old.zip", "rm "),
        ("rm *.zip", "rm *.rar", "rm "),
        ("ls ~", "ls /no/such/place", "ls "),
        ("du dir", "du gone", "du "),
        ("source file.txt", "source gone.nu", "source "),
        ("source-env file.txt", "source-env gone.nu", "source-env "),
        ("watch dir { ls }", "watch gone { ls }", "watch "),
        ("cp file.txt new.txt", "cp gone.txt new.txt", "cp "),
        ("mv old.zip x.zip", "mv gone.zip x.zip", "mv "),
    ] {
        assert_eq!(
            hint(&[valid, missing], typed, &dir),
            valid[typed.len()..],
            "{missing:?} should lose to {valid:?}"
        );
    }
}

#[test]
fn a_line_without_a_valid_alternative_gives_no_hint() {
    let dir = playground();
    assert_eq!(hint(&["cd gone"], "cd ", &dir), "");
    // A file is not a directory.
    assert_eq!(hint(&["cd file.txt"], "cd ", &dir), "");
    assert_eq!(hint(&["cd file.txt", "cd dir"], "cd ", &dir), "dir");
}

#[test]
fn creating_commands_do_not_require_their_path() {
    let dir = playground();
    for line in [
        "save new.json",
        "touch new.txt",
        "mkdir new/deeper",
        "glob *.nothing",
        // The destination of cp and mv need not exist, only the sources.
        "cp file.txt new.txt",
        "mv old.zip renamed.zip",
        "cp file.txt old.zip dir/new",
    ] {
        let typed = &line[..line.find(' ').unwrap_or(line.len())];
        assert_eq!(hint(&[line], typed, &dir), line[typed.len()..], "{line}");
    }
}

#[test]
fn external_and_unknown_commands_are_never_skipped() {
    let dir = playground();
    for line in [
        "^cd gone",
        "git add gone.txt",
        "totally-unknown gone",
        "cd $env.HOME",
        "cd (pwd)",
        "open $nothing",
        "cd -",
    ] {
        let typed = &line[..line.find(' ').unwrap_or(line.len())];
        assert_eq!(hint(&[line], typed, &dir), line[typed.len()..], "{line}");
    }
}

#[test]
fn only_the_first_statement_is_checked() {
    let dir = playground();
    assert_eq!(hint(&["mkdir out; cd out"], "mkdir", &dir), " out; cd out");
    assert_eq!(hint(&["cd gone; ls"], "cd", &dir), "");
}

#[test]
fn a_complete_line_is_never_its_own_hint() {
    let dir = playground();
    // `cd dir` is complete, so the older, longer line is the only thing left to offer.
    assert_eq!(hint(&["cd dir/", "cd dir"], "cd dir", &dir), "/");
    assert_eq!(hint(&["cd dir"], "cd dir", &dir), "");
}

#[test]
fn ranking_prefers_cwd_then_success_then_frequency_then_recency() {
    let dir = playground();
    let here = cwd_str(&dir);
    let elsewhere = "/elsewhere";
    let hint_after = |runs: &[(&str, &str, Option<i64>)]| {
        let mut history = RichHistory::default();
        for (line, cwd, exit) in runs {
            history.run(line, cwd, *exit);
        }
        let mut hinter = NuHinter::new(engine(), Style::new());
        hint_with(&mut hinter, &history, "open ", &here)
    };

    // Run here wins over newer, successful and more frequent runs elsewhere.
    assert_eq!(
        hint_after(&[
            ("open old.zip", &here, Some(1)),
            ("open file.txt", elsewhere, Some(0)),
            ("open file.txt", elsewhere, Some(0)),
            ("open dir", elsewhere, Some(0)),
        ]),
        "old.zip"
    );
    // A success beats a failure, and beats an unknown outcome, however new.
    assert_eq!(
        hint_after(&[
            ("open old.zip", elsewhere, Some(0)),
            ("open file.txt", elsewhere, Some(1)),
        ]),
        "old.zip"
    );
    assert_eq!(
        hint_after(&[
            ("open old.zip", elsewhere, None),
            ("open file.txt", elsewhere, Some(1)),
        ]),
        "old.zip"
    );
    // Run twice beats being the newest.
    assert_eq!(
        hint_after(&[
            ("open file.txt", elsewhere, Some(0)),
            ("open dir", elsewhere, Some(0)),
            ("open file.txt", elsewhere, Some(0)),
            ("open old.zip", elsewhere, Some(0)),
        ]),
        "file.txt"
    );
    // Otherwise the newest wins.
    assert_eq!(
        hint_after(&[
            ("open file.txt", elsewhere, Some(0)),
            ("open old.zip", elsewhere, Some(0)),
        ]),
        "old.zip"
    );
}

#[test]
fn a_run_in_this_cwd_older_than_the_cap_still_counts() {
    let dir = playground();
    let here = cwd_str(&dir);
    let mut history = RichHistory::default();
    history.run("open file.txt", &here, Some(0));
    for _ in 0..200 {
        history.run("open old.zip", "/elsewhere", Some(0));
    }
    let mut hinter = NuHinter::new(engine(), Style::new());
    assert_eq!(hint_with(&mut hinter, &history, "open ", &here), "file.txt");
}

#[test]
fn typing_more_narrows_without_asking_history_again() {
    let dir = playground();
    let cwd = cwd_str(&dir);
    let mut history = RichHistory::default();
    for line in ["open file.txt", "open old.zip", "ls", "open dir"] {
        history.run(line, &cwd, Some(0));
    }
    let mut hinter = NuHinter::new(engine(), Style::new());
    assert_eq!(hint_with(&mut hinter, &history, "o", &cwd), "pen dir");
    let searches = history.searches.load(Ordering::Relaxed);
    assert_eq!(hint_with(&mut hinter, &history, "open ", &cwd), "dir");
    assert_eq!(hint_with(&mut hinter, &history, "open f", &cwd), "ile.txt");
    assert_eq!(hint_with(&mut hinter, &history, "open x", &cwd), "");
    assert_eq!(history.searches.load(Ordering::Relaxed), searches);
    // The history is counted once, not on every keystroke.
    assert_eq!(history.counts.load(Ordering::Relaxed), 1);

    // A line that doesn't extend what was asked for needs history again.
    assert_eq!(hint_with(&mut hinter, &history, "l", &cwd), "s");
    assert!(history.searches.load(Ordering::Relaxed) > searches);
}

#[test]
fn a_new_cwd_or_a_longer_history_asks_again() {
    let (one, two) = (playground(), playground());
    let (one, two) = (cwd_str(&one), cwd_str(&two));
    let mut history = RichHistory::default();
    history.run("open file.txt", &one, Some(0));
    let mut hinter = NuHinter::new(engine(), Style::new());
    assert_eq!(hint_with(&mut hinter, &history, "open ", &one), "file.txt");
    let searches = history.searches.load(Ordering::Relaxed);

    assert_eq!(hint_with(&mut hinter, &history, "open f", &two), "ile.txt");
    assert!(history.searches.load(Ordering::Relaxed) > searches);

    assert_eq!(hint_with(&mut hinter, &history, "open ", &two), "file.txt");

    // Another session saves a line. It is noticed when the line is emptied, which marks a new
    // prompt, and not counted again before.
    history.run("open old.zip", &two, Some(0));
    assert_eq!(hint_with(&mut hinter, &history, "open o", &two), "");
    assert_eq!(hint_with(&mut hinter, &history, "", &two), "");
    assert_eq!(hint_with(&mut hinter, &history, "open o", &two), "ld.zip");
    assert_eq!(history.counts.load(Ordering::Relaxed), 2);
}

#[test]
fn at_most_sixteen_lines_are_checked_and_the_answer_never_depends_on_earlier_keystrokes() {
    let dir = playground();
    let cwd = cwd_str(&dir);
    let gone = |count: usize| {
        let mut lines = vec!["open file.txt".to_owned()];
        lines.extend((0..count).map(|n| format!("open gone{n}.txt")));
        lines
    };

    // 20 newer lines naming paths that are gone hide the valid one past the
    // budget, the second time as much as the first.
    let lines = gone(20);
    let past = history(&lines.iter().map(String::as_str).collect::<Vec<_>>());
    let mut hinter = NuHinter::new(engine(), Style::new());
    assert_eq!(hint_with(&mut hinter, &past, "open ", &cwd), "");
    assert_eq!(hint_with(&mut hinter, &past, "open ", &cwd), "");

    // 15 leave it within reach.
    let lines = gone(15);
    let past = history(&lines.iter().map(String::as_str).collect::<Vec<_>>());
    let mut hinter = NuHinter::new(engine(), Style::new());
    assert_eq!(hint_with(&mut hinter, &past, "open ", &cwd), "file.txt");
}

#[test]
fn hint_completes_by_token_and_by_whole() {
    let dir = playground();
    let mut hinter = NuHinter::new(engine(), Style::new());
    let history = history(&["open  file.txt"]);
    assert_eq!(
        hint_with(&mut hinter, &history, "op", &cwd_str(&dir)),
        "en  file.txt"
    );
    assert_eq!(hinter.complete_hint(), "en  file.txt");
    assert_eq!(hinter.next_hint_token(), "en");
    assert!(hinter.continues_text_before_cursor());
}

/// Typing a line in steps, which narrows the cached candidates, gives the same hint as asking
/// history for that line directly.
#[test]
fn narrowing_matches_asking_fresh() {
    const LINES: &[&str] = &[
        "cd dir",
        "cd dir/",
        "cd gone",
        "cd ",
        "open file.txt",
        "open old.zip",
        "open gone.txt",
        "open",
        "rm old.zip",
        "rm *.zip",
        "rm *.rar",
        "ls",
        "ls dir",
        "ls gone",
        "save a.json",
        "touch new",
        "echo dir",
        "^cd gone",
        "cp file.txt z",
        "mv gone z",
        "c",
        "o",
    ];
    let dir = playground();
    let engine = engine();
    let cwd = cwd_str(&dir);

    // Older lines, then up to 150 newer ones matching `c` and little else: more than the cap, so
    // the candidates for a short prefix are truncated and hide older lines a longer prefix finds.
    // The noise lines name missing files, so each is checked and rejected: they use up the
    // validation budget, which must be spent the same whether their verdicts are cached or not.
    let strategy = (
        vec(select(LINES), 0..300),
        0usize..150,
        select(LINES),
        (0usize..16, 0usize..16),
    );
    TestRunner::new(Config::with_cases(512))
        .run(&strategy, |(lines, noise, typed, (a, b))| {
            let (short, long) = (a.min(b).min(typed.len()), a.max(b).min(typed.len()));
            let (short, long) = (&typed[..short], &typed[..long]);
            let mut lines: Vec<_> = lines.iter().map(|line| line.to_string()).collect();
            lines.extend((0..noise).map(|n| format!("cp n{n} z")));
            let lines: Vec<_> = lines.iter().map(String::as_str).collect();
            let history = history(&lines);

            let mut stepwise = NuHinter::new(engine.clone(), Style::new());
            hint_with(&mut stepwise, &history, short, &cwd);
            let narrowed = hint_with(&mut stepwise, &history, long, &cwd);

            let mut fresh = NuHinter::new(engine.clone(), Style::new());
            let asked = hint_with(&mut fresh, &history, long, &cwd);

            if narrowed == asked {
                Ok(())
            } else {
                Err(TestCaseError::fail(format!(
                    "{short:?} then {long:?} gave {narrowed:?}, fresh gave {asked:?}"
                )))
            }
        })
        .expect("narrowing must agree with a fresh query");
}

/// What completing `line` at its end offers, with `dir` as the working directory.
fn completions(dir: &TempDir, line: &str) -> Vec<String> {
    let mut engine_state =
        nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
    let delta = StateWorkingSet::new(&engine_state).render();
    engine_state.merge_delta(delta).expect("merge_delta");
    let mut stack = Stack::new();
    stack.add_env_var(
        "PWD".to_string(),
        Value::string(cwd_str(dir), Span::unknown()),
    );
    engine_state.merge_env(&mut stack).expect("merge_env");
    nu_cli::CompletionEngine::new(&engine_state, &stack)
        .fetch_completions_at(line, line.len())
        .into_iter()
        .map(|suggestion| suggestion.suggestion.value)
        .collect()
}

/// `BuiltinCompletion::Path { dirs: true, .. }` completes directories only, and `dirs: false`
/// completes files too.
#[test]
fn path_requirements_complete_directories_or_files() {
    let dir = playground();
    let offered = |line| {
        completions(&dir, line)
            .iter()
            .map(|value| value.trim_matches(['/', '\\']).to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(offered("cd "), ["dir"]);
    for line in [
        "open ", "rm ", "ls ", "du ", "source ", "cp ", "mv ", "watch ",
    ] {
        let items = offered(line);
        for wanted in ["dir", "file.txt", "old.zip"] {
            assert!(
                items.iter().any(|item| item == wanted),
                "`{line}` should offer {wanted}, got {items:?}"
            );
        }
    }
    // Commands that create paths keep completing paths by their own shape.
    assert!(offered("save ").contains(&"file.txt".to_owned()));
    assert!(offered("mkdir ").contains(&"dir".to_owned()));
}
