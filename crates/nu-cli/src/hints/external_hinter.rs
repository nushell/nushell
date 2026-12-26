use log::error;
use nu_ansi_term::Style;
use nu_engine::ClosureEvalOnce;
use nu_protocol::{
    PipelineData, Record, Signals, Span, Value,
    engine::{Closure, EngineState, Stack},
};
use nu_utils::time::Instant;
use reedline::{Hinter, History, RepaintSignal};
use std::sync::{Arc, mpsc};
use std::time::Duration;
use unicode_segmentation::UnicodeSegmentation;

/// The result of evaluating the external hinter closure.
///
/// Closures may return a plain string (just the hint) or a record
/// `{hint: string, next_token?: string}` when the default whitespace-based
/// token splitting is not appropriate for the hint text.
struct HintResult {
    /// The hint suffix to display after the cursor.
    hint: String,
    /// Optional override for the next token returned by `next_hint_token`.
    /// When `None`, the default `first_hint_token` splitter is used.
    next_token: Option<String>,
}

type Query = (String, usize, String);
type Answer = (Query, Result<Option<HintResult>, String>);

/// A single worker thread evaluates closures one at a time, draining superseded
/// queries before each run. This caps the work at the running query plus the
/// latest pending one and keeps side-effecting closures from overlapping.
struct HintWorker {
    request_tx: mpsc::Sender<Query>,
    result_rx: mpsc::Receiver<Answer>,
}

/// How long `handle` waits for a fresh answer before returning the carried-over
/// hint and letting the worker request a repaint when it finishes.
const HINT_WAIT: Duration = Duration::from_millis(50);

pub(crate) struct ExternalHinter {
    engine_state: Arc<EngineState>,
    stack: Arc<Stack>,
    closure: Closure,
    style: Style,
    current_hint: String,
    current_next_token: Option<String>,
    last_query: Option<Query>,
    worker: Option<HintWorker>,
    repaint: RepaintSignal,
    #[cfg(test)]
    answered_query: Option<Query>,
}

impl ExternalHinter {
    pub(crate) fn new(
        engine_state: Arc<EngineState>,
        stack: Arc<Stack>,
        closure: Closure,
        style: Style,
        repaint: RepaintSignal,
        signals: Signals,
    ) -> Self {
        let mut routed_engine = (*engine_state).clone();
        routed_engine.set_editor_owned_output(true);
        routed_engine.set_signals(signals);
        Self {
            engine_state: Arc::new(routed_engine),
            stack,
            closure,
            style,
            current_hint: String::new(),
            current_next_token: None,
            last_query: None,
            worker: None,
            repaint,
            #[cfg(test)]
            answered_query: None,
        }
    }

    fn ensure_worker(&mut self) {
        if self.worker.is_some() {
            return;
        }
        self.worker = spawn_worker(
            Arc::clone(&self.engine_state),
            Arc::clone(&self.stack),
            self.closure.clone(),
            self.repaint.clone(),
        );
    }

    fn apply_answer(&mut self, query: Query, answer: Result<Option<HintResult>, String>) {
        if self.last_query.as_ref() != Some(&query) {
            return;
        }
        #[cfg(test)]
        {
            self.answered_query = Some(query);
        }
        match answer {
            Ok(Some(result)) => {
                self.current_next_token = result.next_token;
                self.current_hint = result.hint;
            }
            Ok(None) => {
                self.current_next_token = None;
                self.current_hint = String::new();
            }
            Err(err) => {
                error!("external_hinter: {err}");
                self.current_next_token = None;
                self.current_hint = String::new();
            }
        }
    }

    fn drain_answers(&mut self) {
        let mut answers = Vec::new();
        if let Some(worker) = &self.worker {
            while let Ok(answer) = worker.result_rx.try_recv() {
                answers.push(answer);
            }
        }
        for (query, answer) in answers {
            self.apply_answer(query, answer);
        }
    }

    fn wait_for_current_answer(&mut self) {
        let deadline = Instant::now() + HINT_WAIT;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            let received = self
                .worker
                .as_ref()
                .and_then(|worker| worker.result_rx.recv_timeout(remaining).ok());
            let Some((query, answer)) = received else {
                break;
            };
            let is_current = self.last_query.as_ref() == Some(&query);
            self.apply_answer(query, answer);
            if is_current {
                break;
            }
        }
        self.drain_answers();
    }
}

fn spawn_worker(
    engine_state: Arc<EngineState>,
    stack: Arc<Stack>,
    closure: Closure,
    repaint: RepaintSignal,
) -> Option<HintWorker> {
    let (request_tx, request_rx) = mpsc::channel::<Query>();
    let (result_tx, result_rx) = mpsc::channel::<Answer>();

    let spawned = std::thread::Builder::new()
        .name("nu-external-hinter".into())
        .spawn(move || {
            while let Ok(mut query) = request_rx.recv() {
                while let Ok(newer) = request_rx.try_recv() {
                    query = newer;
                }
                if engine_state.signals().interrupted() {
                    return;
                }
                let answer = crate::completions::catch_completion_panic(|| {
                    evaluate_external_hint(
                        engine_state.as_ref(),
                        &stack,
                        &closure,
                        &query.0,
                        query.1,
                        &query.2,
                    )
                })
                .unwrap_or_else(|_| Err("closure evaluation panicked".to_string()));
                if engine_state.signals().interrupted() {
                    return;
                }
                if result_tx.send((query, answer)).is_err() {
                    return;
                }
                repaint.request_repaint();
            }
        });

    match spawned {
        Ok(_) => Some(HintWorker {
            request_tx,
            result_rx,
        }),
        Err(err) => {
            error!("external_hinter: failed to spawn evaluation thread: {err}");
            None
        }
    }
}

fn evaluate_external_hint(
    engine_state: &EngineState,
    stack: &Arc<Stack>,
    closure: &Closure,
    line: &str,
    pos: usize,
    cwd: &str,
) -> Result<Option<HintResult>, String> {
    // No call span available — this is a reedline hinter callback
    let span = Span::unknown();
    let context = Record::from_raw_cols_vals(
        vec!["line".to_string(), "pos".to_string(), "cwd".to_string()],
        vec![
            Value::string(line, span),
            Value::int(pos as i64, span),
            Value::string(cwd, span),
        ],
        span,
        span,
    )
    .map_err(|err| format!("failed to build context record: {err}"))?;

    // Reuse completion-worker isolation so external commands cannot inherit
    // Reedline's terminal through stdin, stdout or stderr.
    let stack = Stack::with_parent(Arc::clone(stack))
        .suppress_output()
        .suppress_stdin();
    let result = ClosureEvalOnce::try_new(engine_state, &stack, closure.clone(), span)
        .and_then(|eval| eval.add_arg(Value::record(context, span)))
        .and_then(|closure| closure.run_with_input(PipelineData::empty()))
        .and_then(|data| data.into_value(span));

    match result {
        Ok(Value::String { val, .. }) => Ok(Some(HintResult {
            hint: val,
            next_token: None,
        })),
        Ok(Value::Record { val, .. }) => {
            let hint = val
                .get("hint")
                .and_then(|v| v.as_str().ok())
                .map(|s| s.to_string());
            let next_token = val
                .get("next_token")
                .and_then(|v| v.as_str().ok())
                .map(|s| s.to_string());
            match hint {
                Some(hint) => Ok(Some(HintResult { hint, next_token })),
                None => {
                    error!("external_hinter: record return must contain a 'hint' string field");
                    Ok(None)
                }
            }
        }
        Ok(Value::Nothing { .. }) => Ok(None),
        Ok(value) => {
            error!(
                "external_hinter: unsupported closure return type {}",
                value.get_type()
            );
            Ok(None)
        }
        Err(err) => Err(format!("closure evaluation failed: {err}")),
    }
}

#[cfg(test)]
impl ExternalHinter {
    /// Whether the hint on display is the answer to the query being shown,
    /// rather than a suffix carried over from the previous one.
    pub(crate) fn answers_current_query(&self) -> bool {
        self.answered_query.is_some() && self.answered_query == self.last_query
    }
}

impl Hinter for ExternalHinter {
    fn handle(
        &mut self,
        line: &str,
        pos: usize,
        _history: &dyn History,
        use_ansi_coloring: bool,
        cwd: &str,
    ) -> String {
        let same_query = self
            .last_query
            .as_ref()
            .is_some_and(|(last_line, last_pos, last_cwd)| {
                last_line == line && *last_pos == pos && last_cwd == cwd
            });
        let mut dispatched = false;
        if !same_query {
            // Keep the part of the previous hint that still applies while the
            // closure evaluates in the background.
            let shown_line = self
                .last_query
                .take()
                .map(|(last_line, _, _)| last_line)
                .unwrap_or_default();
            let shown = shown_line + &self.current_hint;
            self.current_hint = shown
                .strip_prefix(line)
                .filter(|_| !line.is_empty())
                .unwrap_or_default()
                .to_string();
            self.current_next_token = None;
            #[cfg(test)]
            {
                self.answered_query = None;
            }

            let query = (line.to_string(), pos, cwd.to_string());
            self.last_query = Some(query.clone());
            self.ensure_worker();
            let submitted = self
                .worker
                .as_ref()
                .map(|worker| worker.request_tx.send(query));
            match submitted {
                Some(Ok(())) => dispatched = true,
                Some(Err(err)) => {
                    error!("external_hinter: failed to submit evaluation: {err}");
                    self.current_hint.clear();
                    self.current_next_token = None;
                    self.last_query = None;
                }
                None => {
                    self.current_hint.clear();
                    self.current_next_token = None;
                    self.last_query = None;
                }
            }
        }

        if dispatched {
            self.wait_for_current_answer();
        } else {
            self.drain_answers();
        }

        if use_ansi_coloring && !self.current_hint.is_empty() {
            self.style.paint(&self.current_hint).to_string()
        } else {
            self.current_hint.clone()
        }
    }

    fn complete_hint(&self) -> String {
        self.current_hint.clone()
    }

    fn next_hint_token(&self) -> String {
        if let Some(ref next_token) = self.current_next_token {
            next_token.clone()
        } else {
            first_hint_token(&self.current_hint)
        }
    }

    // The closure hint continues the text before the cursor, so it can stand in for
    // auto-paired closers after it (for example a quote closed immediately after the cursor).
    fn continues_text_before_cursor(&self) -> bool {
        true
    }
}

fn first_hint_token(hint: &str) -> String {
    let mut reached_content = false;
    hint.split_word_bounds()
        .take_while(
            |word| match (word.chars().all(char::is_whitespace), reached_content) {
                (_, true) => false,
                (true, false) => true,
                (false, false) => {
                    reached_content = true;
                    true
                }
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_parser::parse;
    use nu_protocol::{ast::Expr, engine::StateWorkingSet};
    use reedline::FileBackedHistory;

    fn history() -> FileBackedHistory {
        FileBackedHistory::new(10).unwrap()
    }

    fn wait_for_hint(
        hinter: &mut ExternalHinter,
        line: &str,
        pos: usize,
        history: &dyn History,
        colored: bool,
        cwd: &str,
    ) -> String {
        let deadline = nu_utils::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let hint = hinter.handle(line, pos, history, colored, cwd);
            if hinter.answers_current_query() {
                return hint;
            }
            assert!(
                nu_utils::time::Instant::now() < deadline,
                "timed out waiting for external hint for {line:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn create_hinter(source: &str) -> ExternalHinter {
        create_hinter_with_engine(source, EngineState::new())
    }

    fn create_hinter_with_engine(source: &str, engine_state: EngineState) -> ExternalHinter {
        create_hinter_with_signals(source, engine_state, Signals::empty())
    }

    fn create_hinter_with_signals(
        source: &str,
        mut engine_state: EngineState,
        signals: Signals,
    ) -> ExternalHinter {
        let mut working_set = StateWorkingSet::new(&engine_state);
        let parsed = parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "unexpected parse errors: {:?}",
            working_set.parse_errors
        );

        let pipeline = parsed.pipelines.first().unwrap();
        let element = pipeline.elements.first().unwrap();

        let Expr::Closure(block_id) = element.expr.expr else {
            panic!("source did not parse to a closure expression");
        };

        engine_state.merge_delta(working_set.render()).unwrap();

        let closure = Closure {
            block_id,
            captures: vec![],
        };

        ExternalHinter::new(
            Arc::new(engine_state),
            Arc::new(Stack::new()),
            closure,
            Style::new(),
            RepaintSignal::default(),
            signals,
        )
    }

    #[cfg(unix)]
    fn create_external_command_hinter(source: &str) -> ExternalHinter {
        let mut engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        crate::gather_parent_env_vars(&mut engine_state, &std::env::current_dir().unwrap());
        create_hinter_with_engine(source, engine_state)
    }

    #[cfg(unix)]
    #[test]
    fn external_command_is_detached_from_the_shell() {
        // A detached child starts a new session and process group even when the
        // parent is not interactive, as is typical when running tests in CI.
        let mut hinter = create_external_command_hinter(
            r#"{|ctx| ^sh -c 'pgid=$(ps -o pgid= -p $$); if [ "$((pgid))" = "$$" ]; then printf isolated; else printf attached; fi'}"#,
        );

        let hint = wait_for_hint(&mut hinter, "", 0, &history(), false, "/tmp");

        assert_eq!(hint, "isolated");
        assert!(!hinter.stack.suppress_stdin);
    }

    #[cfg(unix)]
    #[test]
    fn detached_external_command_still_receives_pipeline_input() {
        let mut hinter = create_external_command_hinter(
            r#"{|ctx| 'hint text' | ^sh -c 'pgid=$(ps -o pgid= -p $$); if [ "$((pgid))" = "$$" ]; then cat; else printf attached; fi'}"#,
        );

        let hint = wait_for_hint(&mut hinter, "", 0, &history(), false, "/tmp");

        assert_eq!(hint.trim_end(), "hint text");
    }

    #[cfg(unix)]
    #[test]
    fn external_command_stderr_is_off_the_terminal() {
        let mut hinter = create_external_command_hinter(
            "{|ctx| ^sh -c 'if [ /dev/fd/2 -ef /dev/null ]; then printf isolated; else printf attached; fi'}",
        );

        assert_eq!(
            wait_for_hint(&mut hinter, "", 0, &history(), false, "/tmp"),
            "isolated"
        );
    }

    #[cfg(unix)]
    #[test]
    fn intermediate_external_command_stdout_is_off_the_terminal() {
        let mut hinter = create_external_command_hinter(
            "{|ctx| ^sh -c 'test /dev/fd/1 -ef /dev/null'; $env.LAST_EXIT_CODE | into string}",
        );

        assert_eq!(
            wait_for_hint(&mut hinter, "", 0, &history(), false, "/tmp"),
            "0"
        );
    }

    #[cfg(unix)]
    #[test]
    fn external_command_stderr_can_still_be_captured() {
        for source in [
            "{|ctx| ^sh -c 'printf hint-error >&2' | complete | get stderr}",
            "{|ctx| ^sh -c 'printf hint-error >&2' e>| str trim}",
        ] {
            let mut hinter = create_external_command_hinter(source);

            assert_eq!(
                wait_for_hint(&mut hinter, "", 0, &history(), false, "/tmp"),
                "hint-error",
                "{source}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn input_declines_instead_of_reading_the_terminal() {
        let mut hinter =
            create_external_command_hinter("{|ctx| try { input; 'read' } catch {|e| $e.msg }}");

        assert_eq!(
            wait_for_hint(&mut hinter, "", 0, &history(), false, "/tmp"),
            "Interactive input is unavailable in this context"
        );
    }

    #[test]
    fn uses_external_hint_string_and_caches_for_completion() {
        let mut hinter = create_hinter("{|ctx| 'hello there'}");
        let history = history();

        let hint = wait_for_hint(&mut hinter, "echo ", 5, &history, false, "/tmp");
        assert_eq!(hint, "hello there");
        assert_eq!(hinter.complete_hint(), "hello there");
        assert_eq!(hinter.next_hint_token(), "hello");
    }

    #[test]
    fn closure_receives_context_record() {
        let mut hinter = create_hinter("{|ctx| $ctx.line}");
        let history = history();

        let hint = wait_for_hint(&mut hinter, "echo hello", 10, &history, false, "/tmp");
        assert_eq!(hint, "echo hello");
    }

    #[test]
    fn closure_receives_the_supplied_buffer_and_absolute_byte_position() {
        let mut hinter = create_hinter(
            r#"{|ctx| {hint: $"($ctx.line)@($ctx.pos)", next_token: $"pos=($ctx.pos)"}}"#,
        );
        let history = history();

        let hint = wait_for_hint(&mut hinter, "echo 🎉)", 9, &history, false, "/tmp");

        assert_eq!(hint, "echo 🎉)@9");
        assert_eq!(hinter.next_hint_token(), "pos=9");
    }

    #[test]
    fn record_return_with_hint_and_next_token() {
        let mut hinter = create_hinter("{|ctx| {hint: 'hello there', next_token: 'hello'}}");
        let history = history();

        let hint = wait_for_hint(&mut hinter, "echo ", 5, &history, false, "/tmp");
        assert_eq!(hint, "hello there");
        assert_eq!(hinter.complete_hint(), "hello there");
        assert_eq!(hinter.next_hint_token(), "hello");
    }

    #[test]
    fn record_return_with_custom_next_token() {
        let mut hinter =
            create_hinter("{|ctx| {hint: 'hello there friend', next_token: 'hello there'}}");
        let history = history();

        let hint = wait_for_hint(&mut hinter, "echo ", 5, &history, false, "/tmp");
        assert_eq!(hint, "hello there friend");
        assert_eq!(hinter.next_hint_token(), "hello there");
    }

    #[test]
    fn record_return_hint_only_uses_default_next_token() {
        let mut hinter = create_hinter("{|ctx| {hint: 'hello there'}}");
        let history = history();

        let hint = wait_for_hint(&mut hinter, "echo ", 5, &history, false, "/tmp");
        assert_eq!(hint, "hello there");
        assert_eq!(hinter.next_hint_token(), "hello");
    }

    #[test]
    fn null_result_returns_no_hint() {
        let mut hinter = create_hinter("{|ctx| null}");
        let history = history();

        let hint = wait_for_hint(&mut hinter, "echo", 4, &history, false, "/tmp");
        assert_eq!(hint, "");
        assert_eq!(hinter.complete_hint(), "");
        assert_eq!(hinter.next_hint_token(), "");
    }

    #[test]
    fn invalid_return_type_returns_no_hint() {
        let mut hinter = create_hinter("{|ctx| 42}");
        let history = history();

        let hint = wait_for_hint(&mut hinter, "echo", 4, &history, false, "/tmp");
        assert_eq!(hint, "");
        assert_eq!(hinter.complete_hint(), "");
    }

    #[test]
    fn eval_error_returns_no_hint() {
        let mut hinter = create_hinter("{|ctx| 1 / 0}");
        let history = history();

        let hint = wait_for_hint(&mut hinter, "echo", 4, &history, false, "/tmp");
        assert_eq!(hint, "");
        assert_eq!(hinter.complete_hint(), "");
    }

    #[cfg(unix)]
    #[test]
    fn keeps_matching_hint_suffix_while_next_query_is_pending() {
        let mut hinter = create_external_command_hinter(
            "{|ctx| if $ctx.line == 'echo ' { 'hello' } else { ^sh -c 'sleep 0.3; printf NEW' }}",
        );
        let history = history();
        assert_eq!(
            wait_for_hint(&mut hinter, "echo ", 5, &history, false, "/tmp"),
            "hello"
        );
        let started = nu_utils::time::Instant::now();

        let hint = hinter.handle("echo h", 6, &history, false, "/tmp");

        assert_eq!(hint, "ello");
        assert!(started.elapsed() < std::time::Duration::from_millis(150));
        assert_eq!(
            wait_for_hint(&mut hinter, "echo h", 6, &history, false, "/tmp"),
            "NEW"
        );
    }

    #[cfg(unix)]
    #[test]
    fn stale_external_hint_is_discarded() {
        let mut hinter = create_external_command_hinter(
            "{|ctx| if $ctx.line == 'a' { ^sh -c 'sleep 0.3; printf old' } else { 'new' } }",
        );
        let history = history();

        assert_eq!(hinter.handle("a", 1, &history, false, "/tmp"), "");
        assert_eq!(
            wait_for_hint(&mut hinter, "ab", 2, &history, false, "/tmp"),
            "new"
        );
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert_eq!(
            wait_for_hint(&mut hinter, "ab", 2, &history, false, "/tmp"),
            "new"
        );
    }

    #[test]
    fn queued_query_does_not_run_after_interrupt() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let interrupted = Arc::new(AtomicBool::new(false));
        let path =
            std::env::temp_dir().join(format!("nu-hinter-queued-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let path = path.to_string_lossy().replace('\\', "/");
        let source = format!(
            "{{|ctx| if $ctx.line == 'first' {{ 'first' | save --append '{path}'; sleep 400ms }} else {{ 'second' | save --append '{path}' }}; '' }}"
        );
        let mut engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        crate::gather_parent_env_vars(&mut engine_state, &std::env::current_dir().unwrap());
        let mut hinter = create_hinter_with_signals(
            &source,
            engine_state,
            Signals::new(Arc::clone(&interrupted)),
        );
        let history = history();

        let _ = hinter.handle("first", 5, &history, false, "/tmp");
        let deadline = nu_utils::time::Instant::now() + Duration::from_secs(5);
        while !std::fs::read_to_string(&path)
            .unwrap_or_default()
            .contains("first")
        {
            assert!(
                nu_utils::time::Instant::now() < deadline,
                "timed out waiting for the first query to start"
            );
            std::thread::sleep(Duration::from_millis(2));
        }

        let _ = hinter.handle("second", 6, &history, false, "/tmp");
        interrupted.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(600));

        let saved = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        assert!(saved.contains("first"), "{saved:?}");
        assert!(!saved.contains("second"), "{saved:?}");
    }

    #[test]
    fn first_hint_token_empty() {
        assert_eq!(super::first_hint_token(""), "");
    }

    #[test]
    fn first_hint_token_with_leading_whitespace() {
        assert_eq!(super::first_hint_token("   hello world"), "   hello");
    }

    #[test]
    fn first_hint_token_single_word() {
        assert_eq!(super::first_hint_token("hello"), "hello");
    }

    #[test]
    fn first_hint_token_only_whitespace() {
        assert_eq!(super::first_hint_token("   "), "   ");
    }

    #[test]
    fn printing_hinter_routes_output_and_memoizes_unchanged_repaints() {
        let mut engine_state = crate::add_cli_context(nu_command::add_shell_command_context(
            nu_cmd_lang::create_default_context(),
        ));
        engine_state.add_env_var(
            "PWD".into(),
            Value::test_string(
                std::env::current_dir()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            ),
        );
        let mut hinter =
            create_hinter_with_engine(r#"{|ctx| print $"hint:($ctx.line)"; "ok" }"#, engine_state);
        hinter.style = nu_ansi_term::Color::Red.normal();
        let job_output = Arc::clone(&hinter.engine_state.job_output);
        job_output.hold_for_test();
        let history = history();

        assert_eq!(
            wait_for_hint(&mut hinter, "a", 1, &history, false, "/tmp"),
            "ok"
        );
        assert_eq!(job_output.drain().as_deref(), Some("hint:a\n"));

        // Immediate repaint with the same (line, pos, cwd) hits the memo and prints nothing,
        // while still applying use_ansi_coloring changes.
        assert_eq!(
            wait_for_hint(&mut hinter, "a", 1, &history, false, "/tmp"),
            "ok"
        );
        assert_eq!(job_output.drain(), None);
        assert_eq!(
            wait_for_hint(&mut hinter, "a", 1, &history, true, "/tmp"),
            nu_ansi_term::Color::Red.paint("ok").to_string()
        );
        assert_eq!(job_output.drain(), None);

        // Changing line, pos, or cwd each re-evaluates once.
        assert_eq!(
            wait_for_hint(&mut hinter, "ab", 1, &history, false, "/tmp"),
            "ok"
        );
        assert_eq!(job_output.drain().as_deref(), Some("hint:ab\n"));

        assert_eq!(
            wait_for_hint(&mut hinter, "ab", 2, &history, false, "/tmp"),
            "ok"
        );
        assert_eq!(job_output.drain().as_deref(), Some("hint:ab\n"));

        assert_eq!(
            wait_for_hint(&mut hinter, "ab", 2, &history, false, "/var"),
            "ok"
        );
        assert_eq!(job_output.drain().as_deref(), Some("hint:ab\n"));
    }
}
