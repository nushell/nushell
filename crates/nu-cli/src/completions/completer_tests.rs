use super::*;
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
    let found = |s: &str| -> Vec<String> {
        syntax::placeholders(s)
            .into_iter()
            .map(|r| s[r].to_owned())
            .collect()
    };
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
        assert_eq!(placeholder_at(line, cur).map(|r| &line[r]), want);
    }
    assert_eq!(placeholder_at("echo \"a <b> c\"", 9), None);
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
fn worker_parity_path_executables_parse_cache_and_producer_order() {
    let (engine, stack) = (test_engine(), Arc::new(Stack::new()));
    let highlighter = NuHighlighter::new(engine.clone(), stack.clone());
    let mut sharing = NuCompleter::new(engine.clone(), stack.clone()).share_parse_of(&highlighter);
    let mut alone = NuCompleter::new(engine.clone(), stack.clone());

    let mut sync_vals: Vec<String> = CompletionEngine::new(&engine, &stack)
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

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let prog = dir.path().join("make");
        std::fs::write(&prog, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&prog, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.path().join("makefile"), "").unwrap();
        let mut st = Stack::new();
        st.add_env_var(
            "PATH".into(),
            Value::string(dir.path().to_string_lossy(), Span::unknown()),
        );
        // A program on the PATH is offered, and a file beside it that is not one is not. A line
        // that runs it is read as running it, not as a slip of the command `take`.
        let mut on_path = NuCompleter::new(engine.clone(), Arc::new(st));
        let offered = values(&mut on_path, "mak"); // spellchecker:disable-line
        assert!(offered.contains(&"make".to_owned()), "{offered:?}");
        assert!(!offered.contains(&"makefile".to_owned()), "{offered:?}");
        assert!(!values(&mut on_path, "make ").contains(&"take".to_owned()));
    }

    let (unsorted_eng, st) = state_from(
        b"def comp [token] { {completions: [zzz-two, zzz-one], options: {sort: false, filter: false}} }
          @complete comp
          def --wrapped my-cmd [...rest] {}",
    );
    let mut unsorted = NuCompleter::new(unsorted_eng, Arc::new(st));
    for line in ["my-cmd zzz", "my-cmd zzz-"] {
        assert_eq!(values(&mut unsorted, line), ["zzz-two", "zzz-one"]);
    }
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

/// A command that `completions.cache.live` names, by its first words, has no answer kept, and
/// the refresh a menu opens with forgets the answers kept of the others.
#[test]
fn live_commands_keep_no_answer_and_a_refresh_forgets_the_rest() {
    let (eng, mut stack) = state_from(
        b"def comp [] { [apple banana] }\ndef t [x: string@comp] {}\ndef \"v w\" [x: string@comp] {}",
    );
    let mut cfg = eng.get_config().as_ref().clone();
    cfg.completions.cache.live = vec!["v w".into()];
    stack.config = Some(Arc::new(cfg));
    let mut c = NuCompleter::with_cache(
        eng.clone(),
        Arc::new(stack),
        CompletionCache::of_session(&eng),
    );
    assert_eq!(values(&mut c, "v w "), ["apple", "banana"]);
    assert_eq!(c.view.answers_kept(), 0);
    assert_eq!(values(&mut c, "t "), ["apple", "banana"]);
    assert_eq!(c.view.answers_kept(), 1);
    crate::completions::refresh_kept(&eng);
    assert_eq!(c.view.answers_kept(), 0);
}

#[test]
fn cache_retention_refresh_and_environment_invalidation() {
    use nu_protocol::{
        DynamicCompletionCallRef, DynamicSuggestion, PipelineData, ShellError, SyntaxShape,
        engine::Command,
    };

    #[derive(Clone)]
    struct DynamicItems;
    impl Command for DynamicItems {
        fn name(&self) -> &str {
            "dynamic-items"
        }
        fn description(&self) -> &str {
            "dynamic"
        }
        fn signature(&self) -> Signature {
            Signature::build("dynamic-items").required("item", SyntaxShape::String, "item")
        }
        #[expect(deprecated, reason = "dynamic completion API")]
        fn get_dynamic_completion(
            &self,
            engine_state: &EngineState,
            stack: &mut Stack,
            _: DynamicCompletionCallRef,
            _: &ArgType,
            _: nu_protocol::engine::ExperimentalMarker,
        ) -> Result<Option<Vec<DynamicSuggestion>>, ShellError> {
            let s = stack
                .get_env_var(engine_state, "ITEMS")
                .and_then(|v| v.as_str().ok())
                .unwrap_or_default();
            Ok(Some(
                s.lines()
                    .map(|v| DynamicSuggestion {
                        value: v.into(),
                        ..Default::default()
                    })
                    .collect(),
            ))
        }
        fn run(
            &self,
            _: &EngineState,
            _: &mut Stack,
            _: &nu_protocol::engine::Call,
            _: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            Ok(PipelineData::empty())
        }
    }

    let (eng, stack) = state_from(b"def comp [] { [apple banana] }\ndef t [x: string@comp] {}");
    let cache = CompletionCache::default();

    let mut c = NuCompleter::with_cache(eng.clone(), Arc::new(stack.clone()), cache.clone());
    assert_eq!(c.view.answers_kept(), 0);
    assert_eq!(values(&mut c, "t "), ["apple", "banana"]);
    assert_eq!(values(&mut c, "t ba"), ["banana"]); // spellchecker:disable-line
    assert_eq!(values(&mut c, "t a"), ["apple", "banana"]);
    assert_eq!(c.view.answers_kept(), 1);
    assert!(!c.complete_blocking("echo (t ", 8).is_empty() && c.view.answers_kept() == 2);
    drop(c);

    assert_eq!(
        NuCompleter::with_cache(eng.clone(), Arc::new(stack.clone()), cache.clone())
            .view
            .answers_kept(),
        2
    );

    let mut moved = stack.clone();
    moved.add_env_var(
        "PATH".into(),
        Value::string("/somewhere/else", Span::unknown()),
    );
    assert_eq!(
        NuCompleter::with_cache(eng.clone(), Arc::new(moved), cache.clone())
            .view
            .answers_kept(),
        0
    );

    let mut cfg = eng.get_config().as_ref().clone();
    cfg.float_precision = 9;
    let mut local_cfg = stack.clone();
    local_cfg.config = Some(Arc::new(cfg.clone()));
    assert_eq!(
        NuCompleter::with_cache(eng.clone(), Arc::new(local_cfg), cache.clone())
            .view
            .answers_kept(),
        0
    );

    cfg.completions.cache.answers = 0;
    let mut zero_stack = stack.clone();
    zero_stack.config = Some(Arc::new(cfg.clone()));
    let mut zero_local = NuCompleter::with_cache(eng.clone(), Arc::new(zero_stack), cache.clone());
    assert!(
        !zero_local.complete_blocking("t ", 2).is_empty() && zero_local.view.answers_kept() == 0
    );

    let mut zero_eng = (*eng).clone();
    zero_eng.set_config(cfg);
    let mut zero_global = NuCompleter::with_cache(
        Arc::new(zero_eng),
        Arc::new(stack),
        CompletionCache::default(),
    );
    assert!(
        !zero_global.complete_blocking("t ", 2).is_empty() && zero_global.view.answers_kept() == 0
    );

    for src in [
        &b"def comp [token: record] { [$\"($token.text)1\"] }\ndef p [x: string@comp] {}"[..],
        &b"def comp [] { null }\ndef p [x: string@comp] {}"[..],
    ] {
        let (e, s) = state_from(src);
        let mut comp = NuCompleter::new(e, Arc::new(s));
        let _ = values(&mut comp, "p x");
        assert_eq!(comp.view.answers_kept(), 0);
    }

    for (src, line, should_refresh) in [
        (&b"def items [] { $env.ITEMS | lines }\ndef pick [i: string@items] {}"[..], "pick ap", false),
        (&b"def items [] { {completions: ($env.ITEMS | lines), options: {cache: false}} }\ndef pick [i: string@items] {}"[..], "pick ap", true),
        (&b"def items [] { {completions: ($env.ITEMS | lines), fallback: true, options: {cache: false}} }\ndef pick [i: string@items] {}"[..], "pick ap", true),
        (&b"def items [place] { {completions: ($env.ITEMS | lines), options: {cache: false}} }\n@complete items\ndef --wrapped pick [...r] {}"[..], "pick ap", true),
        (&b"$env.config.completions.external.completer = {|b| {completions: ($env.ITEMS | lines), options: {cache: false}} }"[..], "^some-ext ap", true),
    ] {
        let (e, mut s1) = state_from(src);
        s1.add_env_var("ITEMS".into(), Value::string("apple\napricot", Span::unknown()));
        let c_shared = CompletionCache::default();
        let mut p1 = NuCompleter::with_cache(e.clone(), Arc::new(s1.clone()), c_shared.clone());
        assert!(values(&mut p1, line).contains(&"apricot".to_owned()));
        if should_refresh {
            assert_eq!(p1.view.answers_kept(), 0);
        }
        drop(p1);
        let mut s2 = s1.clone();
        s2.add_env_var("ITEMS".into(), Value::string("apple", Span::unknown()));
        assert_eq!(CacheEnv::of(&e, &s1), CacheEnv::of(&e, &s2));
        let mut p2 = NuCompleter::with_cache(e, Arc::new(s2), c_shared);
        assert_eq!(values(&mut p2, line).contains(&"apricot".to_owned()), !should_refresh);
    }

    let dyn_eng = engine_with_decl(DynamicItems);
    let (mut ds1, dcache) = (Stack::new(), CompletionCache::default());
    ds1.add_env_var(
        "ITEMS".into(),
        Value::string("apple\napricot", Span::unknown()),
    );
    assert!(
        values(
            &mut NuCompleter::with_cache(dyn_eng.clone(), Arc::new(ds1.clone()), dcache.clone()),
            "dynamic-items ap"
        )
        .contains(&"apricot".to_owned())
    );
    ds1.add_env_var("ITEMS".into(), Value::string("apple", Span::unknown()));
    assert!(
        !values(
            &mut NuCompleter::with_cache(dyn_eng, Arc::new(ds1), dcache),
            "dynamic-items ap"
        )
        .contains(&"apricot".to_owned())
    );

    for merge_env in [true, false] {
        let (mut e, mut s1, mut s2, c_ext) = (
            base_engine(),
            Stack::new(),
            Stack::new(),
            CompletionCache::default(),
        );
        eval_into(
            &mut e,
            &mut s1,
            b"$env.config.completions.external.completer = {|b| [from-first]}",
            merge_env,
        );
        let env1 = CacheEnv::of(&e, &s1);
        assert_eq!(
            values(
                &mut NuCompleter::with_cache(Arc::new(e.clone()), Arc::new(s1), c_ext.clone()),
                "extcommand x"
            ),
            ["from-first"]
        );
        eval_into(
            &mut e,
            &mut s2,
            b"$env.config.completions.external.completer = {|b| [from-second]}",
            merge_env,
        );
        assert_ne!(env1, CacheEnv::of(&e, &s2));
        assert_eq!(
            values(
                &mut NuCompleter::with_cache(Arc::new(e), Arc::new(s2), c_ext),
                "extcommand x"
            ),
            ["from-second"]
        );
    }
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
            type switch-opts = [(--detach | --orphan), --create(-c): string]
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
            for item in CompletionEngine::new(&engine, &stack)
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
type fmt-opts = [(--json | --yaml), --target: string@targets]
# Diagnostics options
type diag-opts = [--verbose, --quiet]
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
