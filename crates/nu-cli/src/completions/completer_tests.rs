use super::*;
use nu_protocol::IntoValue;
use std::sync::OnceLock;

fn base_engine() -> EngineState {
    static BASE: OnceLock<EngineState> = OnceLock::new();
    let mut engine = BASE
        .get_or_init(|| {
            let mut eng =
                nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
            eng.merge_delta(StateWorkingSet::new(&eng).render())
                .expect("merge_delta");
            eng
        })
        .clone();
    engine.completion = Default::default();
    engine
}

fn test_engine() -> Arc<EngineState> {
    Arc::new(base_engine())
}

fn engine_with_decl(cmd: impl nu_protocol::engine::Command + 'static) -> Arc<EngineState> {
    let mut state = base_engine();
    let mut ws = StateWorkingSet::new(&state);
    ws.add_decl(Box::new(cmd));
    state.merge_delta(ws.render()).unwrap();
    Arc::new(state)
}

fn eval_into(engine: &mut EngineState, stack: &mut Stack, source: &[u8], merge_env: bool) {
    use nu_engine::eval_block;
    use nu_protocol::{PipelineData, debugger::WithoutDebug};

    let mut ws = StateWorkingSet::new(engine);
    let block = parse(&mut ws, None, source, false);
    assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
    engine.merge_delta(ws.render()).expect("merge_delta");
    eval_block::<WithoutDebug>(engine, stack, &block, PipelineData::empty()).expect("eval");
    if merge_env {
        engine.merge_env(stack).expect("merge_env");
    }
}

fn state_from(source: &[u8]) -> (Arc<EngineState>, Stack) {
    let (mut engine, mut stack) = (base_engine(), Stack::new());
    eval_into(&mut engine, &mut stack, source, true);
    (Arc::new(engine), stack)
}

fn values(completer: &mut NuCompleter, line: &str) -> Vec<String> {
    completer
        .complete_blocking(line, line.len())
        .iter()
        .map(|s| s.value.clone())
        .collect()
}

fn place_of(engine: &CompletionEngine, line: &str) -> (String, Option<i64>) {
    let place = engine
        .completer_input_at(line, line.len(), DeclaredInputs::all())
        .get_data_by_key("place")
        .expect("place");
    let kind = place
        .get_data_by_key("kind")
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    (
        kind,
        place.get_data_by_key("index").and_then(|v| v.as_int().ok()),
    )
}

fn token_and_target(
    engine: &CompletionEngine,
    line: &str,
    cursor: usize,
) -> (String, (usize, usize), (usize, usize)) {
    let span_pair = |rec: &Value, key: &str| {
        let span = rec.get_data_by_key(key).unwrap();
        let at = |k| span.get_data_by_key(k).unwrap().as_int().unwrap() as usize;
        (at("start"), at("end"))
    };
    let input = engine.completer_input_at(line, cursor, DeclaredInputs::all());
    let (token, place) = (
        input.get_data_by_key("token").unwrap(),
        input.get_data_by_key("place").unwrap(),
    );
    let text = token
        .get_data_by_key("text")
        .unwrap()
        .coerce_into_string()
        .unwrap();
    (text, span_pair(&token, "span"), span_pair(&place, "target"))
}

#[rustfmt::skip]
const CORPUS: &[&str] = &[
    "ls", "ls foo", "ls foo bar", "ls --long", "ls --long foo", "ls -a foo", "^ls foo",
    "sudo ls foo", "ls | where size > 1", "ls | where size > 1 ", "ls foo ", "1 + 2 ",
    "$env.PATH ", "ls | where size > ", "ls | where size >", "ls | where name == foo and size > 2",
    "1 + 2", "1 + ", "1 ", "$env.PATH", "$env.", "$nu", "each { |x| $x.name }",
    "let x = (ls | where name == foo)", "def foo [] { ls }", "@example\ndef foo [] {}",
    "use std/util [", "ls é foo", "", " ",
];

#[test]
fn placeholders_and_cursor_clamping() {
    let found =
        |s: &str| -> Vec<String> { syntax::placeholders(s).map(|r| s[r].to_owned()).collect() };
    assert_eq!(
        found("git checkout -b <branch> <from-ref>"),
        ["<branch>", "<from-ref>"]
    );
    assert_eq!(found("--name=<value>"), ["<value>"]);
    assert!(found("def f [x: list<int>] {}").is_empty() && found("a <b c> <> < d>").is_empty());

    let query = CompletionQuery::new("ffmpeg -c:v <codec> out.webm\nnext", 15);
    assert_eq!(
        (&*query.typed, &*query.after),
        ("ffmpeg -c:v ", " out.webm")
    );

    let line = "git checkout -b <branch> now";
    for (cur, want) in [
        (15, None),
        (16, Some("<branch>")),
        (20, Some("<branch>")),
        (24, Some("<branch>")),
        (25, None),
    ] {
        assert_eq!(syntax::placeholder_at(line, cur).map(|r| &line[r]), want);
    }
    // A placeholder in a string is text, where quotes are read as the lexer reads them.
    for (line, cur, want) in [
        ("echo \"a <b> c\"", 9, None),
        (r#"echo "a \" <b>""#, 13, None),
        (r#"echo "it's" <b>"#, 13, Some("<b>")),
    ] {
        assert_eq!(
            syntax::placeholder_at(line, cur).map(|r| &line[r]),
            want,
            "{line}"
        );
    }
    for (src, cur, exp_typed, exp_cur) in
        [("ls é", 4, "ls ", 3), ("ls", 99, "ls", 2), ("", 7, "", 0)]
    {
        let q = CompletionQuery::new(src, cur);
        assert_eq!((q.typed(), q.cursor()), (exp_typed, exp_cur));
    }
}

#[test]
fn corpus_site_token_and_gap_invariants() {
    let engine_state = test_engine();
    let engine_state = Loaded::for_line(&engine_state, &Stack::new(), "");
    let engine = CompletionEngine::new(&engine_state, &Stack::new());

    for text in [
        "str trim -- foo",
        "ls  foo",
        "str trim  --char x bar",
        "echo a  | str trim  -c x",
    ] {
        for pos in 0..=text.len() {
            let _ = engine.fetch_completions_within_file("gap.nu", pos, text);
        }
    }

    for line in CORPUS {
        for cursor in (0..=line.len()).filter(|at| line.is_char_boundary(*at)) {
            let contents = &line[..cursor];
            let mut ws = StateWorkingSet::new(&engine_state);
            let offset = ws.next_span_start();
            let block = parse(&mut ws, Some("sweep"), contents.as_bytes(), false);
            let request = engine.request(&ws, contents, offset);
            let site =
                CompletionEngine::resolve_completion_site(&block, &request.context(), contents);
            assert!(site.span.touches(cursor + offset), "{line:?}@{cursor}");

            let (text, at, target) = token_and_target(&engine, contents, cursor);
            assert_eq!(
                at,
                (target.0, target.1.min(contents.len())),
                "{line:?}@{cursor}"
            );
            assert_eq!(
                Some(text.as_str()),
                contents.get(at.0..at.1),
                "{line:?}@{cursor}"
            );
        }
    }
}

#[test]
fn place_kind_and_token_target_matrix() {
    use nu_protocol::engine::{Call as EngineCall, Command};
    use nu_protocol::{Category, PipelineData, ShellError, SyntaxShape};

    #[derive(Clone)]
    struct MyWhere;
    impl Command for MyWhere {
        fn name(&self) -> &str {
            "mywhere"
        }
        fn description(&self) -> &str {
            "path then row condition"
        }
        fn signature(&self) -> Signature {
            Signature::build("mywhere")
                .required("path", SyntaxShape::Filepath, "path")
                .required("cond", SyntaxShape::RowCondition, "condition")
                .category(Category::Custom("test".into()))
        }
        fn run(
            &self,
            _: &EngineState,
            _: &mut Stack,
            _: &EngineCall,
            _: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            Ok(PipelineData::empty())
        }
    }

    let state = engine_with_decl(MyWhere);
    let state = Loaded::for_line(&state, &Stack::new(), "");
    let engine = CompletionEngine::new(&state, &Stack::new());

    #[rustfmt::skip]
    let places = [
        ("ls | where size >", "operator", None), ("ls | where size ==", "operator", None),
        ("ls | where size > 1", "positional", Some(0)), ("ls | where size > ", "positional", Some(0)),
        ("ls | where size >= 1", "positional", Some(0)), ("ls | where size == ", "positional", Some(0)),
        ("ls | where size > 1kb", "positional", Some(0)), ("ls | where size > 1 | get name", "positional", Some(0)),
        ("ls | where size > 1 | get ", "positional", Some(0)), ("ls | where ", "positional", Some(0)),
        ("ls | where", "command", None), ("ls | get", "command", None), ("ls | each", "command", None),
        ("ls | filter", "command", None), ("ls |", "command", None), ("ls | ", "command", None),
        ("mywhere ./data size > 1", "positional", Some(1)), ("mywhere ./data size > ", "positional", Some(1)),
        ("mywhere ./da", "positional", Some(0)),
    ];
    for (line, want_kind, want_idx) in places {
        assert_eq!(
            place_of(&engine, line),
            (want_kind.into(), want_idx),
            "{line:?}"
        );
    }

    #[rustfmt::skip]
    let targets = [
        ("ls -al", 6, "-al", 3), ("ls -al", 4, "-", 3), ("ls -al", 5, "-a", 3),
        // Each flag of a batch has its own span (#12925), but the token is the whole batch, an
        // unknown flag in it included, and separate flags are separate tokens.
        ("ls -lad", 7, "-lad", 3), ("ls -a -l", 8, "-l", 6), ("ls -az", 6, "-az", 3),
        ("ls -za", 6, "-za", 3),
        ("str tri", 7, "tri", 4), ("str tri", 5, "t", 4), ("str tri", 6, "tr", 4),
        ("ls | where size > 1", 13, "si", 11), ("ls | where size > 1", 15, "size", 11),
        ("ls | where size > 1", 17, ">", 16), ("ls | where size > 1", 19, "1", 18),
        ("ls | where size > ", 18, "", 18),
    ];
    for (line, cur, want_text, start) in targets {
        let (text, span, target) = token_and_target(&engine, line, cur);
        assert_eq!((text.as_str(), span.0, target.0), (want_text, start, start));
    }
}

#[test]
fn a_completer_that_shares_a_parse_answers_as_one_that_does_not() {
    let (engine, stack) = (test_engine(), Arc::new(Stack::new()));
    let highlighter = NuHighlighter::new(engine.clone(), stack.clone());
    let mut sharing = NuCompleter::new(engine.clone(), stack.clone()).share_parse_of(&highlighter);
    let mut alone = NuCompleter::new(engine.clone(), stack.clone());

    let loaded = Loaded::for_line(&engine, &stack, "ls | c");
    let mut sync_vals: Vec<String> = CompletionEngine::new(&loaded, &stack)
        .fetch_completions_for_editor("ls | c", 6)
        .into_iter()
        .map(|s| s.suggestion.value)
        .collect();
    sync_vals.sort();
    assert!(sync_vals.iter().any(|v| v == "cd") && !highlighter.parse_cache().holds("ls | c"));

    let shared_ans = sharing.complete_blocking("ls | c", 6);
    assert!(
        highlighter.parse_cache().holds("ls | c")
            && shared_ans == alone.complete_blocking("ls | c", 6)
    );
    let mut worker_vals: Vec<String> = shared_ans.iter().map(|s| s.value.clone()).collect();
    worker_vals.sort();
    assert_eq!(sync_vals, worker_vals);

    assert_eq!(
        sharing.complete_blocking("ls | cd x", 6),
        alone.complete_blocking("ls | cd x", 6)
    );
    assert!(!highlighter.parse_cache().holds("ls | cd x"));
    let mod_line = "use std/assert; assert e";
    assert_eq!(
        sharing.complete_blocking(mod_line, mod_line.len()),
        alone.complete_blocking(mod_line, mod_line.len())
    );
    assert!(highlighter.parse_cache().holds(mod_line));
}

/// A module in a directory of completion modules is loaded once a line names its command, and
/// completes it, while the engine state the completer was given is left as it was.
#[test]
fn a_module_on_demand_completes_its_command_once_named() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("tool-completions.nu"),
        "export extern tool [--fast, --slow]\n",
    )
    .unwrap();
    let on_demand = Arc::new(OnDemand::default());
    on_demand.index_now(&[dir.path()]);
    let engine = test_engine();
    let mut completer =
        NuCompleter::new(Arc::clone(&engine), Arc::new(Stack::new())).loading_on_demand(on_demand);
    assert_eq!(values(&mut completer, "tool --"), ["--fast", "--slow"]);
    assert!(engine.find_decl(b"tool", &[]).is_none());
}

/// Whether the completer of `line`, which answers something else each time it is asked, is asked
/// again once `change` was made to the shell.
fn asked_after(source: &str, line: &str, change: fn(&EngineState, &mut Stack)) -> bool {
    let (engine, mut stack) = state_from(source.as_bytes());
    let ask = |stack: &Stack| {
        let cache = CompletionCache::of_session(&engine);
        let mut prompt = NuCompleter::with_cache(engine.clone(), Arc::new(stack.clone()), cache);
        values(&mut prompt, line)
    };
    let answer = ask(&stack);
    assert_eq!(answer.len(), 1, "{source}");
    change(&engine, &mut stack);
    ask(&stack) != answer
}

fn set(stack: &mut Stack, engine: &EngineState, change: impl FnOnce(&mut nu_protocol::Config)) {
    let mut config = stack.get_config(engine).as_ref().clone();
    change(&mut config);
    stack.add_env_var(
        "config".into(),
        config.clone().into_value(Span::test_data()),
    );
    stack.config = Some(Arc::new(config));
}

/// The answer of a completer that is told nothing of the word is kept for the next prompt, until
/// what it may depend on changes or a menu is opened to refresh it.
#[test]
fn an_answer_is_kept_while_the_shell_is_as_it_was() {
    type Change = fn(&EngineState, &mut Stack);
    let changes: [(&str, Change); 7] = [
        ("a variable", |_, s| {
            s.add_env_var("ITEMS".into(), Value::test_string("x"))
        }),
        ("the path", |_, s| {
            s.add_env_var("PATH".into(), Value::test_string("/x"))
        }),
        (
            "the directory",
            // A directory `PWD` may be everywhere: `/` is no absolute path on Windows, and the
            // temporary directory ends in a separator, which `PWD` must not.
            |_, s| {
                let dir = env!("CARGO_MANIFEST_DIR");
                s.add_env_var("PWD".into(), Value::test_string(dir))
            },
        ),
        ("a setting", |e, s| set(s, e, |c| c.float_precision += 1)),
        ("keeping none", |e, s| {
            set(s, e, |c| c.completions.cache.answers = 0)
        }),
        ("being live", |e, s| {
            set(s, e, |c| c.completions.cache.live = vec!["t".into()])
        }),
        ("a refresh", |e, _| crate::completions::refresh_kept(e)),
    ];
    let source = "def comp [] { [(random uuid)] }\ndef t [x: string@comp] {}";
    assert!(!asked_after(source, "t ", |_, _| {}));
    // As each prompt sets them.
    assert!(!asked_after(source, "t ", |_, s| {
        s.add_env_var("CMD_DURATION_MS".into(), Value::test_string("7"))
    }));
    for (changed, change) in changes {
        assert!(asked_after(source, "t ", change), "{changed}");
    }
}

/// A completer that is told of the word, or asks not to be kept, is asked each time.
#[rstest::rstest]
#[case::told_of_the_word(
    "t ",
    "def comp [token] { [(random uuid)] }\ndef t [x: string@comp] {}"
)]
#[case::asking(
    "t ",
    "def comp [] { {completions: [(random uuid)], options: {cache: false}} }\ndef t [x: string@comp] {}"
)]
#[case::beside_files(
    "t ",
    "def comp [] { {completions: [(random uuid)], fallback: true, options: {cache: false}} }\ndef t [x: string@comp] {}"
)]
#[case::of_a_command(
    "t ",
    "def comp [] { {completions: [(random uuid)], options: {cache: false}} }\n@complete comp\ndef --wrapped t [...r] {}"
)]
#[case::of_the_user(
    "^t ",
    "$env.config.completions.external.completer = {|b| {completions: [(random uuid)], options: {cache: false}} }"
)]
fn a_completer_that_cannot_be_kept_is_asked_each_time(#[case] line: &str, #[case] source: &str) {
    assert!(asked_after(source, line, |_, _| {}));
}

#[test]
fn exhaustive_byte_offset_sweep_across_completer_status_and_highlighter() {
    use crate::status_line::{NuStatusLine, StatusStyles};
    use nu_ansi_term::{Color, Style};
    use nu_protocol::StatusLineConfig;
    use reedline::{Highlighter, StatusLine};

    let (engine, st) = state_from(
        br#"
            def git-refs [] { [main develop 0.10.0 0.100.0] }
            type switch-opts = ((--detach | --orphan), --create(-c): string)
            extern "git" [-C: directory]
            extern "git switch" [...switch-opts, branch?: string@git-refs]
        "#,
    );
    let stack = Arc::new(st);
    let highlighter = NuHighlighter::new(engine.clone(), stack.clone());
    let mut completer =
        NuCompleter::new(engine.clone(), stack.clone()).share_parse_of(&highlighter);
    let mut status_line = NuStatusLine::new(
        engine.clone(),
        stack.clone(),
        highlighter.parse_cache(),
        StatusLineConfig {
            preview: false,
            ..StatusLineConfig::default()
        },
        StatusStyles::new(
            Style::new().fg(Color::DarkGray),
            Style::new().fg(Color::Red),
        ),
    );
    let check_span = |line: &str, s: reedline::Span| {
        assert!(s.start <= s.end && s.end <= line.len());
        assert!(line.is_char_boundary(s.start) && line.is_char_boundary(s.end));
    };

    for line in [
        "export d",
        "export ",
        "overlay use ",
        "ls | where nope ",
        "if $row.size > 1kb and ",
        "match $x { 1 => ",
        "match  $row.type { 1 => 2 }",
        r#"match $row.type { "{" => 1, "#,
        r#"git -C "my dir" switch --"#,
        r#"$"hi (ls | where name == '🦀' )""#,
        "let 🦀 = {日本語: 42}; $🦀.日",
        "[[a b]; [1 2]] | each {|r| if $r.a == 1 ",
        "sudo -u ",
        "echo 'unclosed 🦀 中文",
        "ls o> ",
        "@example 'demo' { ls }\ndef foo [--bar(-b): int] {",
        "1 + ",
        "not ",
        "git checkout -b <branch> <from-ref>",
        "^%ls --al",
        "[[size]; [1kb]] | where $in.size >= ",
        "alias co = git switch; co --",
    ] {
        for byte in 0..=line.len() {
            for item in completer.complete_blocking(line, byte).iter() {
                check_span(line, item.span);
            }
            let loaded = Loaded::for_file(&engine, &stack, line, byte);
            for item in CompletionEngine::new(&loaded, &stack)
                .fetch_completions_within_file("sweep.nu", byte, line)
            {
                check_span(line, item.suggestion.span);
            }
            let _ = status_line.status(line, byte, 100, false);
            assert_eq!(highlighter.highlight(line, byte).raw_string(), line);
        }
    }
}

#[test]
fn shared_cache_isolates_blocked_items_and_propagates_spread_group_metadata() {
    let (engine, st) = state_from(
        b"def targets [] { [linux macos] }
# Output format options
type fmt-opts = ((--json | --yaml), --target: string@targets)
# Diagnostics options
type diag-opts = (--verbose, --quiet)
extern mycmd [...fmt-opts, ...diag-opts]",
    );
    let (stack, shared_cache, line) = (Arc::new(st), CompletionCache::default(), "mycmd --json --");

    let mut plain = NuCompleter::with_cache(engine.clone(), stack.clone(), shared_cache.clone())
        .with_blocked_items(false);
    let plain_vals = values(&mut plain, line);
    assert!(
        !plain_vals.iter().any(|v| v == "--yaml" || v == "--json")
            && plain_vals.iter().any(|v| v == "--target")
    );

    let mut panel_comp =
        NuCompleter::with_cache(engine.clone(), stack.clone(), shared_cache.clone())
            .with_blocked_items(true);
    let panel_items = panel_comp.complete_blocking(line, line.len());
    let yaml = panel_items.iter().find(|s| s.value == "--yaml").unwrap();
    let verbose = panel_items.iter().find(|s| s.value == "--verbose").unwrap();
    assert_eq!(yaml.group.as_deref(), Some("Output format options"));
    assert!(yaml.disabled.as_deref().unwrap().contains("--json"));
    assert_eq!(
        (verbose.group.as_deref(), verbose.disabled.as_deref()),
        (Some("Diagnostics options"), None)
    );

    let mut plain_after =
        NuCompleter::with_cache(engine, stack, shared_cache).with_blocked_items(false);
    assert!(!values(&mut plain_after, line).iter().any(|v| v == "--yaml"));
}

/// The terminal is marked taken once for each run of an `@interactive` completer, however it
/// ends, and never for one that is not.
#[test]
fn terminal_taken_marks_once_per_interactive_completion_and_zero_otherwise() {
    use std::sync::atomic::Ordering::Relaxed;
    let (engine, stack) = state_from(
        b"
            @interactive
            def interactive-ok [token] { ['picked'] }
            def cmd-ok [arg: string@interactive-ok] {}

            @interactive
            def interactive-err [token] { error make { msg: 'boom' } }
            def cmd-err [arg: string@interactive-err] {}

            @interactive
            def interactive-panic [token] { panic 'boom' }
            def cmd-panic [arg: string@interactive-panic] {}

            def regular-comp [token] { ['regular'] }
            def cmd-regular [arg: string@regular-comp] {}
        ",
    );
    let (taken, marks) = TerminalTaken::counted();
    let mut completer = NuCompleter::new(engine, Arc::new(stack)).with_terminal_taken(taken);

    assert!(values(&mut completer, "cmd-regular r").contains(&"regular".to_owned()));
    assert!(!completer.complete_blocking("ls --", 5).is_empty());
    assert_eq!(marks.load(Relaxed), 0);

    let ok = completer.complete("cmd-ok p", 8);
    assert!(ok.suggestions().iter().any(|s| s.value == "picked"));
    assert_eq!(marks.load(Relaxed), 1);

    // While another line is answered, what the last one was given stands for that line, so the
    // editor does not take its shared prefix as one of this line's.
    match completer.complete("cmd-regular r", 13) {
        CompletionResult::Stale { origin, .. } => {
            assert!(origin.matches("cmd-ok p", 8) && !origin.matches("cmd-regular r", 13));
        }
        other => panic!("{other:?}"),
    }

    assert!(completer.complete("cmd-err p", 9).suggestions().is_empty());
    assert_eq!(marks.load(Relaxed), 2);

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        completer.complete("cmd-panic p", 11)
    }));
    let panicked = panicked.expect("a completer's panic is contained");
    assert!(panicked.suggestions().is_empty());
    assert_eq!(marks.load(Relaxed), 3);

    assert!(!completer.complete_blocking("ls -", 4).is_empty());
    assert_eq!(marks.load(Relaxed), 3);
}

/// `completions.opening` opens the closure a completed command takes, and only while it is on.
#[test]
fn opening_follows_its_setting() {
    let engine = test_engine();
    let opening_of = |opening: bool| {
        let mut config = engine.get_config().as_ref().clone();
        config.completions.opening = opening;
        let mut stack = Stack::new();
        stack.config = Some(Arc::new(config));
        NuCompleter::new(engine.clone(), Arc::new(stack))
            .complete_blocking("[1] | eac", 9)
            .iter()
            .find(|s| s.value == "each")
            .map(|s| s.opening.is_some())
    };
    assert_eq!(opening_of(true), Some(true));
    assert_eq!(opening_of(false), Some(false));
}

/// An answer is the answer of the question it was made for: one made for a line asked before is
/// not one for the same line asked again since.
#[test]
fn an_answer_is_of_the_question_it_was_made_for() {
    let mut completer = NuCompleter::new(test_engine(), Arc::new(Stack::new()));
    let (requests, asked) = mpsc::channel();
    let (answer, answers) = mpsc::channel();
    completer.worker = Some(Worker {
        requests,
        answers,
        pending: None,
        asked: 0,
    });
    for line in ["ls a", "ls b", "ls a"] {
        completer.complete(line, line.len());
    }
    let questions: Vec<Question> = asked.try_iter().collect();
    let offer = |value: &str| -> Suggestions {
        Arc::from([reedline::Suggestion {
            value: value.into(),
            ..Default::default()
        }])
    };
    for (question, value) in [(&questions[0], "stale"), (&questions[2], "fresh")] {
        let answered = (question.1.clone(), offer(value), false);
        answer.send((question.0, answered)).expect("sent");
    }
    let shown = completer.complete("ls a", 4);
    let shown: Vec<_> = shown
        .suggestions()
        .iter()
        .map(|s| s.value.clone())
        .collect();
    assert_eq!(shown, ["fresh"]);
}

/// Taking an offer in a quoted word replaces all of the word, however its quotes are escaped,
/// and nothing past a quote that is not closed.
#[test]
fn an_offer_in_a_quoted_word_replaces_all_of_it() {
    for (line, cursor, taken) in [
        (
            r#"open "foo bar\"baz.txt" | lines"#,
            9,
            r#"open "new" | lines"#,
        ),
        (
            r#"open "foo bar\"baz.txt" | lines"#,
            10,
            r#"open "new" | lines"#,
        ),
        (
            r#"open "foo bar\"baz.txt" | lines"#,
            16,
            r#"open "new" | lines"#,
        ),
        (
            r#"open --file="my file" | lines"#,
            16,
            r#"open --file="new" | lines"#,
        ),
        ("open 'my file.txt' | lines", 9, r#"open "new" | lines"#),
        ("open `my file.txt` | lines", 9, r#"open "new" | lines"#),
        (r#"open "foo bar | lines"#, 9, r#"open "new" bar | lines"#),
    ] {
        let query = CompletionQuery::new(line, cursor);
        let quote = line.find(['"', '\'', '`']).expect("a quote");
        let span = reedline::Span::new(quote, cursor);
        let mut found = vec![SemanticSuggestion::new(
            "\"new\"",
            SuggestionKind::File,
            span,
        )];
        query.widen(&mut found);
        let span = found[0].suggestion.span;
        let value = &found[0].suggestion.value;
        let line_taken = format!("{}{value}{}", &line[..span.start], &line[span.end..]);
        assert_eq!(line_taken, taken, "{line}@{cursor}");
    }
}

/// A child test process owns its stdout, so the flags it writes can be read back without changing
/// the keyboard mode of the terminal the tests run in.
#[cfg(unix)]
#[test]
fn interactive_completer_suspends_kitty_flags() {
    const CHILD: &str = "NU_TEST_KITTY_COMPLETER";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    "completions::completer::completer_tests::",
                    "interactive_completer_suspends_kitty_flags"
                ),
                "--no-capture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout} {output:?}");
        let (push, pop) = ("\x1b[>1u", "\x1b[<1u");
        let expected = format!("start{push}{pop}ok{push}{pop}okend");
        assert!(stdout.contains(&expected), "{stdout:?}");
        return;
    }

    let (mut engine, mut stack) = (crate::add_cli_context(base_engine()), Stack::new());
    eval_into(
        &mut engine,
        &mut stack,
        b"
        @interactive
        def pick [token] { print --raw -n 'ok'; ['picked'] }
        def demo [arg: string@pick] {}
        ",
        true,
    );
    let terminal = TerminalTaken::default();
    let mut completer =
        NuCompleter::new(Arc::new(engine), Arc::new(stack)).with_terminal_taken(terminal.clone());
    print!("start");
    {
        let _kitty = terminal.kitty_scope(true);
        completer.complete_blocking("ls --", 5);
        assert!(!completer.complete("demo p", 6).suggestions().is_empty());
    }
    completer.complete("demo q", 6);
    print!("end");
}
