//! The rows of completion's sources, kept in the session's table cache as their refresh
//! policies say: providers named by externs, and the pipelines value completions read.

use super::support::{merge_input, new_engine};
use nu_cli::NuCompleter;
use nu_engine::eval_block;
use nu_parser::parse;
use nu_protocol::{
    PipelineData, Span, Value,
    debugger::WithoutDebug,
    engine::{EngineState, Stack, StateWorkingSet},
};
use nu_utils::time::Instant;
use reedline::Completer;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// An engine with declarations loaded, working in a directory of its own, whose cache of
/// completion sources lives as long as the session.
struct Session {
    engine: EngineState,
    stack: Stack,
    dir: tempfile::TempDir,
}

impl Session {
    /// A session whose declarations are `source(dir)`, `dir` being its working directory.
    fn new(source: impl FnOnce(&Path) -> String) -> Self {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let source = source(dir.path());
        let (_, _, mut engine, mut stack) = new_engine();
        let mut working_set = StateWorkingSet::new(&engine);
        let _ = parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{:#?}",
            working_set.parse_errors
        );
        let loaded = merge_input(source.as_bytes(), &mut engine, &mut stack);
        assert!(loaded.is_ok(), "{loaded:?}");
        let pwd = Value::string(dir.path().to_string_lossy(), Span::unknown());
        stack.add_env_var("PWD".into(), pwd);
        Self { engine, stack, dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, contents: &str) {
        std::fs::write(self.path(name), contents).expect("written");
    }

    fn completer(&self) -> NuCompleter {
        NuCompleter::new(Arc::new(self.engine.clone()), Arc::new(self.stack.clone()))
    }

    /// What the line editor offers at the end of `line`, sorted, quotes aside.
    fn offered(&self, line: &str) -> Vec<String> {
        let mut out: Vec<String> = (self.completer().complete_blocking(line, line.len()).iter())
            .map(|s| s.value.trim_matches(['\'', '"', '`']).to_owned())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// What `command` evaluates to, as text.
    fn run(&mut self, command: &str) -> String {
        let block = {
            let mut working_set = StateWorkingSet::new(&self.engine);
            let block = parse(&mut working_set, None, command.as_bytes(), false);
            assert!(working_set.parse_errors.is_empty(), "{command}");
            let delta = working_set.render();
            self.engine.merge_delta(delta).expect("merge");
            block
        };
        let out = eval_block::<WithoutDebug>(
            &self.engine,
            &mut self.stack,
            &block,
            PipelineData::empty(),
        )
        .expect("the command runs");
        let value = out.body.into_value(Span::unknown()).expect("a value");
        value.coerce_into_string().expect("text")
    }

    /// How many times the provider counting into `runs` ran.
    fn runs(&self) -> usize {
        std::fs::read_to_string(self.path("runs")).map_or(0, |runs| runs.len())
    }

    /// `completion preview` at the end of `line`: each value and how fresh its source is.
    fn previewed(&mut self, line: &str) -> Vec<String> {
        let command = format!(
            "completion preview r#'{line}'# | each {{|row| $'($row.value) ($row.refresh)' }} | str join (char nl)"
        );
        self.run(&command).lines().map(str::to_owned).collect()
    }

    /// The freshness `completion inspect` reports for the sources kept whose name starts so.
    fn freshness(&mut self, source: &str) -> Vec<String> {
        let command = format!(
            "completion inspect 'x' | get cache | where ($it.source | str starts-with r#'{source}'#) | get freshness | str join (char nl)"
        );
        self.run(&command).lines().map(str::to_owned).collect()
    }

    /// Wait until `done` holds, for at most five seconds.
    fn wait_until(&mut self, mut done: impl FnMut(&mut Self) -> bool) {
        let started = Instant::now();
        while !done(self) {
            assert!(started.elapsed() < Duration::from_secs(5), "never settled");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// An extern whose versions come from a provider that counts its runs in `runs` and reads the
/// versions from `version`, under `attribute`.
fn counting(attribute: &str) -> impl FnOnce(&Path) -> String {
    move |dir: &Path| {
        let (runs, version) = (dir.join("runs"), dir.join("version"));
        std::fs::write(&version, "v1").expect("written");
        format!(
            "
            {attribute}
            def versions [] {{ 'x' | save --append r#'{runs}'#; open r#'{version}'# | lines }}
            extern tool [version: string@versions.value]
            ",
            runs = runs.display(),
            version = version.display(),
        )
    }
}

#[test]
fn refresh_once_runs_a_provider_once() {
    let mut session = Session::new(counting("@refresh once"));
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.runs(), 1);
    assert_eq!(session.freshness("versions"), ["fresh"]);
}

/// A declaration made since does not make a provider's rows stale.
#[test]
fn a_new_declaration_keeps_once_rows() {
    let mut session = Session::new(counting("@refresh once"));
    assert_eq!(session.offered("tool "), ["v1"]);
    session.run("def unrelated [] { 1 }; 'declared'");
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.runs(), 1);
}

#[test]
fn refresh_live_runs_a_provider_every_time() {
    let mut session = Session::new(counting("@refresh live"));
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.runs(), 2);
    assert_eq!(session.previewed("tool "), ["v1 live"]);
}

/// With `completions.cache_size = 0`, nothing is kept from one request to the next.
#[test]
fn cache_size_zero_keeps_no_source() {
    let session = Session::new(|dir| {
        format!(
            "$env.config.completions.cache_size = 0\n{}",
            counting("@refresh once")(dir)
        )
    });
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.runs(), 2);
}

/// What a provider gives is kept clipped, as the data value completions read is.
#[test]
fn a_provider_is_kept_clipped() {
    let session = Session::new(|_| {
        "
        def many [] { 1..3000 | each {|i| $'v($i)' } }
        extern tool [version: string@many.value]
        "
        .to_owned()
    });
    assert_eq!(session.offered("tool v1999"), ["v1999"]);
    assert!(session.offered("tool v2999").is_empty());
}

/// Each `completion preview` is a request of its own: a live source runs for every one.
#[test]
fn refresh_live_runs_for_every_preview() {
    let mut session = Session::new(counting("@refresh live"));
    assert_eq!(session.previewed("tool "), ["v1 live"]);
    session.write("version", "v2");
    assert_eq!(session.previewed("tool "), ["v2 live"]);
    assert_eq!(session.runs(), 2);
}

#[test]
fn refresh_after_a_time_to_live() {
    let session = Session::new(counting("@refresh 300ms"));
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.runs(), 1);
    std::thread::sleep(Duration::from_millis(400));
    // The stale rows are refreshed, and the line editor's answer waits for them.
    session.write("version", "v2");
    assert_eq!(session.offered("tool "), ["v2"]);
    assert_eq!(session.runs(), 2);
}

#[test]
fn refresh_when_a_watched_file_changes() {
    let session = Session::new(|dir| {
        let marker = dir.join("marker");
        std::fs::write(&marker, "a").expect("written");
        counting(&format!("@refresh --watch [r#'{}'#]", marker.display()))(dir)
    });
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.runs(), 1);
    session.write("marker", "bb");
    assert_eq!(session.offered("tool "), ["v1"]);
    assert_eq!(session.runs(), 2);
}

/// Gap M: when a watched or traced file changes on disk, the very next completion request waits
/// the foreground budget and returns fresh rows instead of flashing stale data.
#[test]
fn watched_file_change_returns_fresh_rows_on_very_next_request() {
    let mut session = Session::new(|dir| {
        let marker = dir.join("index");
        let version = dir.join("version");
        std::fs::write(&marker, "a").expect("written");
        std::fs::write(&version, "v1").expect("written");
        format!(
            "
            @refresh --watch [r#'{marker}'#] 5sec
            def versions [] {{ open r#'{version}'# | lines }}
            extern tool [version: string@versions.value]
            ",
            marker = marker.display(),
            version = version.display(),
        )
    });
    assert_eq!(session.previewed("tool "), ["v1 fresh"]);
    session.write("version", "v2");
    session.write("index", "bb-merged");
    // The very next preview and the very first line-editor worker answer see fresh rows, not stale.
    assert_eq!(session.previewed("tool "), ["v2 fresh"]);
    session.write("version", "v3");
    session.write("index", "ccc-merged-again");
    let mut completer = session.completer();
    let _ = completer.complete("tool ", "tool ".len());
    let started = Instant::now();
    while completer.poll_completion() == reedline::CompletionStatus::Pending {
        assert!(started.elapsed() < Duration::from_secs(5), "never answered");
        std::thread::sleep(Duration::from_millis(5));
    }
    let result = completer.complete("tool ", "tool ".len());
    assert!(
        !result.is_provisional(),
        "first worker answer after watched file change should be final, not stale/provisional"
    );
    let values: Vec<&str> = result
        .suggestions()
        .iter()
        .map(|s| s.value.as_str())
        .collect();
    assert_eq!(values, ["v3"]);
}

/// A provider that only reads files is fresh until one of them changes: `open` is traced.
#[test]
fn a_file_a_provider_opened_invalidates_its_rows() {
    let mut session = Session::new(|dir| {
        let version = dir.join("version");
        std::fs::write(&version, "v1").expect("written");
        format!(
            "
            def versions [] {{ open r#'{version}'# | lines }}
            extern tool [version: string@versions.value]
            ",
            version = version.display(),
        )
    });
    assert_eq!(session.offered("tool "), ["v1"]);
    let inspect = session.run(
        "completion inspect 'x' | get cache | where ($it.source | str starts-with versions) | first | $'($in.refresh) ($in.watched | str join)'",
    );
    assert_eq!(
        inspect,
        format!("once {}", session.path("version").display())
    );
    session.write("version", "v2");
    assert_eq!(session.offered("tool "), ["v2"]);
}

/// Stale rows are offered at once, said to be refreshing, and fresh ones replace them.
#[test]
fn stale_rows_then_fresh_ones() {
    let mut session = Session::new(|dir| {
        let version = dir.join("version");
        std::fs::write(&version, "v1").expect("written");
        format!(
            "
            def versions [] {{ sleep 200ms; open r#'{version}'# | lines }}
            extern tool [version: string@versions.value]
            ",
            version = version.display(),
        )
    });
    assert_eq!(session.previewed("tool "), ["v1 fresh"]);
    session.write("version", "v2");
    assert_eq!(session.previewed("tool "), ["v1 refreshing"]);
    session.wait_until(|session| session.freshness("versions") == ["fresh"]);
    assert_eq!(session.previewed("tool "), ["v2 fresh"]);
}

/// A run that no newer request wants is stopped.
#[test]
fn runs_no_request_wants_are_cancelled() {
    let session = Session::new(|dir| {
        format!(
            "
            def slow [] {{ sleep 1sec; 'x' | save --append r#'{done}'#; [late] }}
            def quick [] {{ [soon] }}
            extern tool [version: string@slow.value]
            extern other [name: string@quick.value]
            ",
            done = dir.join("done").display(),
        )
    });
    let mut completer = session.completer();
    let _ = completer.complete("tool ", 5);
    std::thread::sleep(Duration::from_millis(300));
    // A new line no longer wants `slow`.
    let _ = completer.complete("other ", 6);
    let started = Instant::now();
    while completer.complete("other ", 6).suggestions().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(5), "never answered");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        !session.path("done").exists(),
        "the slow provider ran to its end"
    );
}

/// The user's own pipeline is a source too: what `ls` and `open` read is traced.
#[test]
fn value_completions_go_through_the_cache() {
    let mut session = Session::new(|_| String::new());
    session.write("a.txt", "");
    session.write("data.json", r#"{"alpha": 1}"#);
    assert!(
        session
            .offered("ls | where name == ")
            .contains(&"a.txt".to_owned())
    );
    session.write("b.txt", "");
    assert!(
        session
            .offered("ls | where name == ")
            .contains(&"b.txt".to_owned())
    );
    assert_eq!(session.offered("open data.json | get "), ["alpha"]);
    session.write("data.json", r#"{"beta": 1}"#);
    assert_eq!(session.offered("open data.json | get "), ["beta"]);
    assert_eq!(session.freshness("pipeline open data.json"), ["fresh"]);
}

/// Asks `completer` on `line` the way the line editor does, polling between requests, until
/// an answer is final; returns it, and whether a provisional one came first.
fn settled(completer: &mut NuCompleter, line: &str) -> (Vec<String>, bool) {
    use reedline::CompletionStatus;
    let started = Instant::now();
    let mut provisional = false;
    loop {
        let result = completer.complete(line, line.len());
        if !result.is_provisional() {
            let values = result.suggestions().iter().map(|s| s.value.clone());
            return (values.collect(), provisional);
        }
        provisional = true;
        while completer.poll_completion() == CompletionStatus::Pending {
            assert!(started.elapsed() < Duration::from_secs(5), "never answered");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// One completer serves a whole prompt: an answer still streaming in is provisional, and a
/// later request on the same line asks again instead of offering what was shown as final.
#[test]
fn one_completer_streams_provisionally_and_asks_again() {
    let session = Session::new(|dir| {
        let version = dir.join("version");
        std::fs::write(&version, "v1").expect("written");
        format!(
            "
            @refresh live
            def versions [] {{ sleep 300ms; open r#'{version}'# | lines }}
            extern tool [version: string@versions.value]
            ",
            version = version.display(),
        )
    });
    let mut completer = session.completer();
    // The provider outlasts the foreground budget: the first answers come before its rows.
    let (first, provisional) = settled(&mut completer, "tool ");
    assert_eq!(first, ["v1"]);
    assert!(provisional, "the streaming answer was offered as final");
    session.write("version", "v2");
    let (second, provisional) = settled(&mut completer, "tool ");
    assert_eq!(
        second,
        ["v2"],
        "a live source was answered from the first request"
    );
    assert!(provisional);
}

/// An answer the line editor never took is dropped once it asks for another line: going back
/// to the first line asks again.
#[test]
fn an_answer_not_taken_goes_with_the_next_request() {
    use reedline::CompletionStatus;
    let session = Session::new(|dir| {
        let version = dir.join("version");
        std::fs::write(&version, "v1").expect("written");
        format!(
            "
            @refresh live
            def versions [] {{ open r#'{version}'# | lines }}
            extern tool [version: string@versions.value]
            ",
            version = version.display(),
        )
    });
    let mut completer = session.completer();
    let started = Instant::now();
    let answered = |completer: &mut NuCompleter, line: &str| {
        completer.complete(line, line.len());
        while completer.poll_completion() == CompletionStatus::Pending {
            assert!(started.elapsed() < Duration::from_secs(5), "never answered");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    // The answer to `tool ` arrives, but the line changes before it is taken, and changes back
    // before the answer to the new line arrives.
    answered(&mut completer, "tool ");
    session.write("version", "v2");
    completer.complete("tool v", "tool v".len());
    let (again, _) = settled(&mut completer, "tool ");
    assert_eq!(again, ["v2"], "an answer to an earlier request was offered");
}
