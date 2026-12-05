//! Completion delegation: a wrapper's command line (`sudo`, `env`, ...) and a completer's
//! `{delegate: {from}}` both complete part of the line as a command line of its own, and
//! their answers replace the right bytes of the line that was typed.
//!
//! Every test runs over [`PROGRAMS`], the only things on `PATH`, and a working directory
//! holding `notes.txt` and `docs/`.

use super::{
    harness::Session,
    support::{merge_input, new_program_engine},
};
use nu_cli::{CompletionEngine, NuCompleter};
use nu_protocol::engine::{EngineState, Stack};
use proptest::{
    collection::vec,
    sample::select,
    test_runner::{Config, TestCaseError, TestRunner},
};
use reedline::Suggestion;
use rstest::rstest;
use std::{env::consts::EXE_SUFFIX, sync::Arc};
use tempfile::TempDir;

/// The programs on `PATH`.
const PROGRAMS: &[&str] = &["git", "gitk", "grep", "sleep", "ls"];

/// An engine over the fixture, with `setup` evaluated in it, and the temporary directory it
/// lives in.
struct Fixture {
    _root: TempDir,
    engine_state: Arc<EngineState>,
    stack: Arc<Stack>,
}

impl Fixture {
    fn new(setup: &str) -> Self {
        let (root, mut engine_state, mut stack) = new_program_engine(PROGRAMS);
        if !setup.is_empty() {
            merge_input(setup.as_bytes(), &mut engine_state, &mut stack).expect("setup runs");
            engine_state
                .merge_env(&mut stack)
                .expect("setup environment");
        }
        Self {
            _root: root,
            engine_state: Arc::new(engine_state),
            stack: Arc::new(stack),
        }
    }

    /// A fixture whose external completer is `closure`.
    fn with_completer(closure: &str) -> Self {
        Self::new(&format!(
            "$env.config.completions.external.completer = {closure}"
        ))
    }

    fn complete(&self, line: &str) -> Arc<[Suggestion]> {
        self.complete_at(line, line.len())
    }

    fn complete_at(&self, line: &str, cursor: usize) -> Arc<[Suggestion]> {
        NuCompleter::new(Arc::clone(&self.engine_state), Arc::clone(&self.stack))
            .complete_blocking(line, cursor)
    }
}

/// A program's file name on this platform.
fn program(name: &str) -> String {
    format!("{name}{EXE_SUFFIX}")
}

fn values(suggestions: &[Suggestion]) -> Vec<String> {
    suggestions.iter().map(|s| s.value.clone()).collect()
}

/// The text of `line` a suggestion replaces.
#[track_caller]
fn replaced<'a>(line: &'a str, suggestion: &Suggestion) -> &'a str {
    line.get(suggestion.span.start..suggestion.span.end)
        .unwrap_or_else(|| {
            panic!(
                "{:?} replaces {}..{}, which is not text of {line:?}",
                suggestion.value, suggestion.span.start, suggestion.span.end
            )
        })
}

/// Every suggestion replaces `token`, the word being completed.
#[track_caller]
fn assert_replace(line: &str, suggestions: &[Suggestion], token: &str) {
    assert!(!suggestions.is_empty(), "{line:?} completed to nothing");
    for suggestion in suggestions {
        assert_eq!(
            replaced(line, suggestion),
            token,
            "{line:?}: {suggestion:?}"
        );
    }
}

/// Wrapper prefixes: each is a complete wrapper invocation after which a command starts.
const PREFIXES: &[&str] = &[
    "sudo",
    "sudo -u root",
    "sudo -Eu root",
    "sudo -E -u root",
    "sudo --user=root",
    "sudo --user root",
    "sudo -E FOO=1",
    "sudo --",
    "doas",
    "doas -u root",
    "doas -C /etc/doas.conf -s",
    "env",
    "env A=1 B=2",
    "env -i -u A",
    "env -i - A=1",
    "env -",
    "env -S 'a b' A=1",
    "nice",
    "nice -n 5",
    "nice -n5",
    "nice -10",
    "nice --adjustment=5",
    "nohup",
    "time",
    "time -p -o out",
    "timeout 5",
    "timeout -s KILL 5",
    "timeout --kill-after=1 5",
    "^watch -n 2",
    "^watch -d -t",
    "xargs",
    "xargs -n 1 -I {}",
    "xargs -0 -P 4",
    "exec",
    "exec -a name",
];

#[rstest]
#[case::sudo("sudo gi")]
#[case::sudo_valued_option("sudo -u root gi")]
#[case::sudo_cluster("sudo -Eu root gi")]
#[case::sudo_long_equals("sudo --user=root gi")]
#[case::sudo_long_separate("sudo --user root gi")]
#[case::sudo_assignment("sudo -E FOO=1 gi")]
#[case::doas("doas -u root gi")]
#[case::env_assignments("env A=1 B=2 gi")]
#[case::env_unset("env -u A gi")]
#[case::env_dash("env -i - A=1 gi")]
#[case::timeout_duration("timeout 5 sudo gi")]
#[case::timeout_options("timeout -s KILL 5 gi")]
#[case::nice("nice -n 5 gi")]
#[case::nohup("nohup gi")]
#[case::time("time -p gi")]
#[case::watch("^watch -n 2 gi")]
#[case::xargs("xargs -n 1 gi")]
#[case::exec("exec gi")]
#[case::recursion("sudo env FOO=1 timeout 5 gi")]
#[case::deep_recursion("sudo -u root env A=1 nice -n 5 nohup gi")]
#[case::after_a_pipe("ls | sudo gi")]
fn a_wrapped_command_head_completes_programs_in_place(#[case] line: &str) {
    let suggestions = Fixture::new("").complete(line);

    assert_eq!(values(&suggestions), [program("git"), program("gitk")]);
    assert_replace(line, &suggestions, "gi");
}

/// The head of a wrapped line names programs: `sudo l` is not `let`, and `sudo gr` is not
/// `grid` or `group-by`. `ls` is a program on this `PATH`, so it may be offered as one.
#[test]
fn a_wrapped_command_head_offers_no_nushell_commands() {
    let fixture = Fixture::new("");

    assert_eq!(values(&fixture.complete("sudo gr")), [program("grep")]);
    for line in ["sudo l", "env A=1 l", "timeout 5 l", "exec l"] {
        let suggestions = fixture.complete(line);
        assert!(
            suggestions
                .iter()
                .all(|s| s.value != "let" && s.value != "grid" && s.value != "group-by"),
            "{line:?} offered {:?}",
            values(&suggestions)
        );
        // The program `ls` is what the head completes, not Nushell's command.
        assert!(values(&suggestions).contains(&program("ls")), "{line:?}");
    }
}

/// Every prefix in [`PREFIXES`] hands the head to the programs, and so does any chain of them:
/// the property that makes `sudo env FOO=1 timeout 5 git` work.
#[test]
fn any_chain_of_wrappers_completes_the_command_it_runs() {
    let fixture = Fixture::new("");
    let strategy = vec(select(PREFIXES), 1..5);

    TestRunner::new(Config::with_cases(96))
        .run(&strategy, |chain| {
            let line = format!("{} gi", chain.join(" "));
            let suggestions = fixture.complete(&line);

            let expected = [program("git"), program("gitk")];
            if values(&suggestions) != expected {
                return Err(TestCaseError::fail(format!(
                    "{line:?} gave {:?}",
                    values(&suggestions)
                )));
            }
            for suggestion in suggestions.iter() {
                if line.get(suggestion.span.start..suggestion.span.end) != Some("gi") {
                    return Err(TestCaseError::fail(format!(
                        "{line:?}: {suggestion:?} does not replace `gi`"
                    )));
                }
            }
            Ok(())
        })
        .expect("a chain of wrappers completes the command at its end");
}

/// A wrapped command's arguments go to the external completer as a line of its own, and the
/// answer replaces the word that was typed, not a word of the wrapped line.
#[rstest]
#[case::sudo("sudo git ch", "git ch", "ch")]
#[case::sudo_option("sudo -u root git ch", "git ch", "ch")]
#[case::sudo_cluster("sudo -Eu root git ch", "git ch", "ch")]
#[case::doas("doas -u root git ch", "git ch", "ch")]
#[case::env("env A=1 B=2 git ch", "git ch", "ch")]
#[case::timeout_sudo("timeout 5 sudo git ch", "git ch", "ch")]
#[case::nice("nice -n 5 git ch", "git ch", "ch")]
#[case::nohup("nohup git ch", "git ch", "ch")]
#[case::xargs("xargs -n 1 git ch", "git ch", "ch")]
#[case::exec("exec git ch", "git ch", "ch")]
#[case::empty_slot("sudo -u root git checkout ", "git checkout ", "")]
#[case::recursion("sudo env FOO=1 timeout 5 git ch", "git ch", "ch")]
// The cursor is on the wrapper's own words, so the line is the wrapper's.
#[case::wrapper_option("sudo --back", "sudo --back", "--back")]
#[case::option_value("sudo -p ro", "sudo -p ro", "ro")]
#[case::assignment("env A=", "env A=", "A=")]
#[case::duration("timeout 5", "timeout 5", "5")]
fn wrapped_arguments_complete_as_a_line_of_their_own(
    #[case] line: &str,
    #[case] buffer: &str,
    #[case] token: &str,
) {
    // The buffer in brackets, so that a space it ends with stays in the value.
    let fixture = Fixture::with_completer("{|buffer| [$'buf:[($buffer)]']}");
    let suggestions = fixture.complete(line);

    assert_eq!(
        values(&suggestions),
        [format!("buf:[{buffer}]")],
        "{line:?}"
    );
    assert_replace(line, &suggestions, token);
}

/// Without an external completer a wrapped command's arguments are files, as a bare external
/// call's are.
#[test]
fn wrapped_arguments_fall_back_to_files() {
    let fixture = Fixture::new("");

    for line in [
        "sudo cat no",
        "env A=1 cat no",
        "timeout 5 cat no",
        "exec cat no",
    ] {
        let suggestions = fixture.complete(line);
        assert_eq!(values(&suggestions), ["notes.txt"], "{line:?}");
        assert_replace(line, &suggestions, "no");
    }

    let suggestions = fixture.complete("sudo -u root cat do");
    assert_eq!(
        values(&suggestions),
        [format!("docs{}", std::path::MAIN_SEPARATOR)]
    );
}

/// A wrapped `extern` or custom command completes from its signature; Nushell's own command
/// of the same name as a program does not take the line over.
#[test]
fn a_wrapped_signature_is_used_and_a_builtin_is_not() {
    let fixture = Fixture::new(
        "extern git [--paginate(-p)]
        def mytool [--verbose] {}",
    );

    for line in ["sudo git --pag", "env A=1 git --pag", "timeout 5 git --pag"] {
        let suggestions = fixture.complete(line);
        assert_eq!(values(&suggestions), ["--paginate"], "{line:?}");
        assert_replace(line, &suggestions, "--pag");
    }
    assert_eq!(
        values(&fixture.complete("sudo mytool --ver")),
        ["--verbose"]
    );

    // `ls` is a program here, with no flags to offer; Nushell's `ls` has `--all`.
    for line in ["sudo ls --a", "exec ls --a"] {
        assert!(
            !values(&fixture.complete(line)).contains(&"--all".to_string()),
            "{line:?} completed Nushell's `ls`"
        );
    }
}

/// A completer asking to complete from a byte offset gets the line from there completed as a
/// command line of its own, with the answer on the line it was given.
#[rstest]
#[case::head("xcmd gi", 5, "gi")]
#[case::after_an_option("xcmd -x gi", 8, "gi")]
#[case::after_multibyte("xcmd é gi", 8, "gi")]
#[case::after_a_pipe("pre | xcmd gi", 11, "gi")]
#[case::into_a_wrapper("xcmd sudo -u root gi", 5, "gi")]
#[case::into_a_chain("xcmd env A=1 timeout 5 gi", 5, "gi")]
fn a_completer_can_delegate_the_rest_of_the_line(
    #[case] line: &str,
    #[case] from: usize,
    #[case] token: &str,
) {
    let fixture = Fixture::with_completer(&format!("{{|buffer| {{delegate: {{from: {from}}}}}}}"));
    let suggestions = fixture.complete(line);

    assert_eq!(values(&suggestions), [program("git"), program("gitk")]);
    assert_replace(line, &suggestions, token);
}

/// In a parsed file the word under the cursor runs on past it; the answer replaces all of it,
/// as it does for a word that is not delegated.
#[test]
fn a_delegated_word_is_replaced_whole_in_a_file() {
    let fixture = Fixture::with_completer("{|buffer| {delegate: {from: 5}}}");
    let engine = CompletionEngine::new(&fixture.engine_state, &fixture.stack);

    for source in ["xcmd gitZZ one", "xcmd gitZZ", "xcmd sudo gitZZ one"] {
        let cursor = source.find("ZZ").expect("a marker");
        let suggestions = engine.fetch_completions_within_file("file.nu", cursor, source);
        let suggestion = suggestions
            .iter()
            .find(|item| item.suggestion.value == program("git"))
            .unwrap_or_else(|| panic!("no program completion for {source:?}"));

        let span = suggestion.suggestion.span;
        assert_eq!(&source[span.start..span.end], "gitZZ", "{source:?}");
    }
}

/// A delegation from the end of the line completes an empty line: every program.
#[test]
fn delegating_from_the_end_completes_an_empty_command() {
    let fixture = Fixture::with_completer("{|buffer| {delegate: {from: 5}}}");
    let suggestions = fixture.complete("xcmd ");

    assert_eq!(suggestions.len(), PROGRAMS.len());
    assert_replace("xcmd ", &suggestions, "");
}

/// A delegation the line cannot honour declines, so the next source answers: the files, as if
/// the completer had returned `null`.
#[rstest]
#[case::negative("xcmd no", "-1")]
#[case::past_the_end("xcmd no", "99999")]
#[case::just_past_the_end("xcmd no", "8")]
#[case::huge("xcmd no", "9223372036854775807")]
#[case::inside_a_character("xcmd é no", "6")]
#[case::not_an_int("xcmd no", "'a'")]
#[case::float("xcmd no", "1.5")]
#[case::nothing("xcmd no", "null")]
fn a_delegation_the_line_cannot_honour_declines(#[case] line: &str, #[case] from: &str) {
    let declined = Fixture::with_completer("{|buffer| null}").complete(line);
    let delegating =
        Fixture::with_completer(&format!("{{|buffer| {{delegate: {{from: {from}}}}}}}"));

    assert_eq!(values(&declined), ["notes.txt"]);
    assert_eq!(delegating.complete(line), declined, "from: {from}");
}

#[rstest]
#[case::empty_record("{delegate: {}}")]
#[case::not_a_record("{delegate: 5}")]
#[case::nothing("{delegate: null}")]
#[case::paths_not_a_closure("{delegate: {from: 5, paths: 'x'}}")]
fn a_malformed_delegate_declines(#[case] returned: &str) {
    let declined = Fixture::with_completer("{|buffer| null}").complete("xcmd no");
    let delegating = Fixture::with_completer(&format!("{{|buffer| {returned}}}"));

    assert_eq!(delegating.complete("xcmd no"), declined, "{returned}");
}

/// A completer that delegates the line it was given, which would loop, stops at the depth
/// limit rather than running forever.
#[test]
fn a_delegation_to_itself_stops() {
    let fixture = Fixture::with_completer("{|buffer| {delegate: {from: 0}}}");
    let _ = fixture.complete("xcmd no");

    let fixture = Fixture::new("");
    let line = format!("{}gi", "sudo ".repeat(40));
    let _ = fixture.complete(&line);
}

/// A `paths` closure stands in for the filesystem in the delegated line, and `commands` for
/// `PATH`; neither shows the machine the shell runs on.
#[test]
fn a_delegate_can_bring_its_own_paths_and_commands() {
    let fixture = Fixture::with_completer(
        "{|buffer| if ($buffer | str starts-with 'xcmd ') {
            {delegate: {from: 5,
                paths: {|dir| match $dir {
                    '.' => ['etc/', 'motd', 'my notes'],
                    'etc/' => ['hosts', 'ssh/'],
                    _ => (error make {msg: 'no such directory'}),
                }},
                commands: {|| ['foo', 'fob', 'bar']},
            }}
        }}",
    );

    // A command head comes from `commands`; the local `PATH` is not consulted.
    let suggestions = fixture.complete("xcmd fo");
    assert_eq!(values(&suggestions), ["fob", "foo"]);
    assert_replace("xcmd fo", &suggestions, "fo");

    // Arguments are paths, from `paths`, with directories marked and the span on the typed word.
    // A name the remote shell would split is quoted for it, then for Nushell, which passes the
    // inner quotes on: `my notes` arrives there as `'my notes'`.
    let suggestions = fixture.complete("xcmd cat e");
    assert_eq!(values(&suggestions), ["etc/", "`'my notes'`"]);
    assert_replace("xcmd cat e", &suggestions, "e");

    let suggestions = fixture.complete("xcmd cat etc/");
    assert_eq!(values(&suggestions), ["etc/hosts", "etc/ssh/"]);
    assert_replace("xcmd cat etc/", &suggestions, "etc/");

    // The prefix match first; `ssh/` also holds an `h`.
    let suggestions = fixture.complete("xcmd cat etc/h");
    assert_eq!(values(&suggestions), ["etc/hosts", "etc/ssh/"]);

    // The local `notes.txt` and `docs/` are not offered.
    for typed in ["xcmd cat no", "xcmd cat do"] {
        let offered = values(&fixture.complete(typed));
        assert!(
            !offered
                .iter()
                .any(|value| value.contains("notes.txt") || value.contains("docs")),
            "{typed}: {offered:?}"
        );
    }

    // A name that needs quoting is quoted for the remote shell, then for Nushell.
    let suggestions = fixture.complete("xcmd cat my");
    assert_eq!(values(&suggestions), ["`'my notes'`"]);

    // A failing closure offers nothing, not the local files.
    assert!(fixture.complete("xcmd cat nodir/n").is_empty());

    // The sources carry through the wrappers the delegated line is made of.
    let suggestions = fixture.complete("xcmd sudo -u root env A=1 fo");
    assert_eq!(values(&suggestions), ["fob", "foo"]);
    assert_replace("xcmd sudo -u root env A=1 fo", &suggestions, "fo");
    // The prefix match first; `hosts` also holds an `s`.
    assert_eq!(
        values(&fixture.complete("xcmd sudo cat etc/s")),
        ["etc/ssh/", "etc/hosts"]
    );
}

/// The sources of a delegation stand for another machine, which is slow to ask: a source asked
/// the same question on the next keystroke is not run again.
#[test]
fn a_delegates_sources_are_not_run_again_for_the_next_keystroke() {
    let log_dir = TempDir::new().expect("a temporary directory");
    let log = log_dir.path().join("asked");
    let fixture = Fixture::with_completer(&format!(
        "{{|buffer| if ($buffer | str starts-with 'xcmd ') {{
            {{delegate: {{from: 5,
                paths: {{|dir| $'paths($dir)(char nl)' | save --append '{log}'; ['rustc-notes', 'rust-toolchain', 'docs/']}},
                commands: {{|| $'commands(char nl)' | save --append '{log}'; ['cat', 'cargo']}},
            }}}}
        }}}}",
        log = log.display()
    ));
    let mut session = Session::new(&fixture.engine_state, &fixture.stack);
    let asked = || std::fs::read_to_string(&log).unwrap_or_default();

    // Typing on within a word asks nothing more.
    for line in ["xcmd cat ", "xcmd cat r", "xcmd cat ru", "xcmd cat rus"] {
        session.complete(line, line.len());
    }
    assert_eq!(asked(), "paths.\n");

    // Another directory is another question, and so is the list of commands.
    session.complete("xcmd cat docs/", 14);
    session.complete("xcmd c", 6);
    session.complete("xcmd ca", 7);
    assert_eq!(asked(), "paths.\npathsdocs/\ncommands\n");

    // The answer is the same as the one that was asked for.
    let kept = session.complete("xcmd cat rust", 13);
    assert_eq!(
        super::harness::values(&kept),
        ["rustc-notes", "rust-toolchain"]
    );
}

/// A delegation from inside a quoted string (`ssh host 'cat f`) inserts words that are valid
/// for the remote shell and inside the string, which a quote of the remote shell's own might
/// not be.
#[rstest]
#[case::single_quoted("'", "xcmd 'cat ", 6, &["a\\\"b", "my\\ notes", "plain"])]
#[case::double_quoted("\\\"", "xcmd \"cat ", 6, &["a\\\\\\\"b", "it\\\\'s", "my\\\\ notes", "plain"])]
fn a_delegation_inside_a_string_inserts_words_that_stay_in_it(
    #[case] quote: &str,
    #[case] line: &str,
    #[case] from: usize,
    #[case] expected: &[&str],
) {
    // The names `it's` and `a"b` and `my notes` cannot be written bare for a shell. A single quote
    // is not possible inside a single-quoted string at all, so it is not offered there.
    let fixture = Fixture::with_completer(&format!(
        "{{|buffer| {{delegate: {{from: {from}, inside: \"{quote}\",
            paths: {{|dir| [\"it's\", 'a\"b', 'my notes', 'plain']}}}}}}}}"
    ));
    let suggestions = fixture.complete(line);
    let mut offered = values(&suggestions);
    offered.sort_unstable();

    assert_eq!(offered, expected, "{line:?}");
    assert_replace(line, &suggestions, "");
}

/// A delegation that is a path (`scp host:dir/f`) completes one path of the other machine, from
/// the byte it names, and the word is quoted for Nushell only: the file is read as it stands.
#[test]
fn a_delegated_path_completes_the_part_after_the_host() {
    let fixture = Fixture::with_completer(
        "{|buffer| {delegate: {from: 10, path: true,
            paths: {|dir| match $dir {
                '.' => ['etc/', 'motd', 'my notes'],
                'etc/' => ['hosts'],
                _ => (error make {msg: 'no such directory'}),
            }}}}}",
    );

    let suggestions = fixture.complete("xcmd host:");
    assert_eq!(values(&suggestions), ["etc/", "motd", "`my notes`"]);
    assert_replace("xcmd host:", &suggestions, "");

    let suggestions = fixture.complete("xcmd host:m");
    assert_eq!(values(&suggestions), ["motd", "`my notes`"]);
    assert_replace("xcmd host:m", &suggestions, "m");

    let suggestions = fixture.complete("xcmd host:etc/");
    assert_eq!(values(&suggestions), ["etc/hosts"]);
    assert_replace("xcmd host:etc/", &suggestions, "etc/");

    // Not the local files, whatever goes wrong.
    assert!(fixture.complete("xcmd host:nodir/n").is_empty());
}

/// The external completer the user configured knows the local machine: a line for another one
/// is not completed by it, nor by the files of this one.
#[test]
fn a_remote_line_is_not_completed_by_the_external_completer() {
    let remote = |delegate: &str| {
        Fixture::with_completer(&format!(
            "{{|buffer| if ($buffer | str starts-with 'xcmd ') {{ {{delegate: {delegate}}} }} else {{ ['local-answer'] }}}}"
        ))
    };

    let local = remote("{from: 5}");
    assert_eq!(values(&local.complete("xcmd cat lo")), ["local-answer"]);

    let other_machine = remote("{from: 5, paths: {|dir| ['remote-file']}}");
    assert_eq!(
        values(&other_machine.complete("xcmd cat re")),
        ["remote-file"]
    );
    assert!(other_machine.complete("xcmd cat lo").is_empty());
}

/// What the property tests type: wrappers, options, assignments, quotes and brackets, and
/// characters wider than a byte.
const WORDS: &[&str] = &[
    "sudo", "doas", "env", "nice", "nohup", "time", "timeout", "^watch", "xargs", "exec", "-u",
    "-n", "-Eu", "-", "--", "--user=x", "--user", "-é", "A=1", "=", "é=", "5", "gi", "git", "é",
    "'q", "\"", "$x", "(", ")", "{", "}", "[", "|", ";", "..", "~/", "/", "", "ls", "let",
    "extern", "xcmd",
];

/// Whatever is typed, wherever the cursor is, completing neither panics nor answers outside the
/// line: not for the wrappers, and not for a completer that delegates from anywhere.
#[test]
fn completing_arbitrary_wrapper_lines_never_panics() {
    let plain = Fixture::new("");
    let delegating = Fixture::with_completer(
        "{|buffer|
            let bytes = ($buffer | encode utf8 | length)
            {delegate: {from: ($bytes * 7 // 10 - 2)}}
        }",
    );
    let strategy = (vec(select(WORDS), 0..9), 0usize..64, 0usize..3);

    TestRunner::new(Config::with_cases(256))
        .run(&strategy, |(words, cursor, spaces)| {
            let line = words.join(&" ".repeat(spaces + 1));
            let cursor = cursor.min(line.len() + 2);

            for fixture in [&plain, &delegating] {
                for suggestion in fixture.complete_at(&line, cursor).iter() {
                    let (start, end) = (suggestion.span.start, suggestion.span.end);
                    if start > end || line.get(start..end).is_none() {
                        return Err(TestCaseError::fail(format!(
                            "{line:?} at {cursor}: {:?} replaces {start}..{end}",
                            suggestion.value
                        )));
                    }
                }
            }
            Ok(())
        })
        .expect("completion stays on the line");
}

/// Every position of a wrapper line is covered, not just the ones a random draw reaches.
#[test]
fn completing_every_position_of_a_wrapper_line_stays_on_the_line() {
    let fixture = Fixture::new("");

    for line in [
        "sudo -Eu root env A=1 timeout 5 nice -n 5 gi é",
        "^watch -n 2 xargs -I {} git ch",
        "exec -a é git",
    ] {
        for cursor in 0..=line.len() + 1 {
            for suggestion in fixture.complete_at(line, cursor).iter() {
                assert!(
                    line.get(suggestion.span.start..suggestion.span.end)
                        .is_some(),
                    "{line:?} at {cursor}: {suggestion:?}"
                );
            }
        }
    }
}

/// The standard library's `ssh` extern completes the remote command on the remote host. The
/// `ssh` here is a script that logs how it was run and answers as a host would; nothing
/// reaches the network.
#[cfg(unix)]
mod ssh {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fixture with a fake `ssh` that runs `behaviour` (a shell script body after logging).
    fn fixture_with_ssh(behaviour: &str) -> (Fixture, std::path::PathBuf) {
        let (root, mut engine_state, mut stack) = new_program_engine(PROGRAMS);
        let log = root.path().join("ssh.log");
        let script = root.path().join("bin").join("ssh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\n{behaviour}\n",
                log.display()
            ),
        )
        .expect("a fake ssh");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("an executable ssh");

        nu_std::load_standard_library(&mut engine_state).expect("the standard library loads");
        merge_input(b"use std/completions *", &mut engine_state, &mut stack).expect("use");
        engine_state.merge_env(&mut stack).expect("environment");
        let fixture = Fixture {
            _root: root,
            engine_state: Arc::new(engine_state),
            stack: Arc::new(stack),
        };
        (fixture, log)
    }

    const HOST: &str = "case \"$*\" in
        *'ls -1Ap'*) printf 'etc/\\nmotd\\n' ;;
        *compgen*) printf 'foo\\nfob\\nfoo\\n' ;;
    esac";

    #[rstest]
    #[case::command("ssh host fo", &["fob", "foo"], "fo")]
    #[case::connection_options("ssh -p 2222 -i key -o X=y host fo", &["fob", "foo"], "fo")]
    #[case::attached_option("ssh -p2222 host fo", &["fob", "foo"], "fo")]
    #[case::options_after_the_host("ssh host -t fo", &["fob", "foo"], "fo")]
    #[case::user_and_host("ssh me@host fo", &["fob", "foo"], "fo")]
    #[case::wrapped_remote("ssh host sudo env A=1 fo", &["fob", "foo"], "fo")]
    #[case::dashed_remote_arguments("ssh host ls -la et", &["etc/"], "et")]
    #[case::remote_files("ssh host cat mo", &["motd"], "mo")]
    #[case::after_a_pipe("echo hi | ssh host fo", &["fob", "foo"], "fo")]
    fn the_remote_line_completes_from_the_remote_host(
        #[case] line: &str,
        #[case] expected: &[&str],
        #[case] token: &str,
    ) {
        let (fixture, _) = fixture_with_ssh(HOST);
        let suggestions = fixture.complete(line);

        assert_eq!(values(&suggestions), expected, "{line:?}");
        assert_replace(line, &suggestions, token);
    }

    #[test]
    fn the_remote_listing_never_asks_and_repeats_only_the_connection_options() {
        let (fixture, log) = fixture_with_ssh(HOST);
        // `-v` and `-t` do not choose how to connect; `-p`, `-i`, `-J`, `-o`, `-F` and `-l` do.
        fixture.complete("ssh -v -t -p 2222 -i key -J jump -o X=y -F cfg -l me host fo");

        let logged = std::fs::read_to_string(log).expect("ssh was run");
        assert_eq!(
            logged.lines().next(),
            Some(
                "-n -o BatchMode=yes -o ConnectTimeout=3 -p 2222 -i key -J jump -o X=y -F cfg \
                 -l me host bash -c 'compgen -c' 2>/dev/null || sh -c 'IFS=:; for d in $PATH; \
                 do ls -1 \"$d\"; done' 2>/dev/null"
            )
        );
    }

    #[test]
    fn a_directory_is_quoted_for_the_remote_shell() {
        let (fixture, log) = fixture_with_ssh(HOST);
        let lines = [
            "ssh host cat dir/x",
            "ssh host cat `my dir/x",
            "ssh host cat \"it's/x",
            "ssh host cat ~/sub/x",
            "ssh host cat ~/x",
            "ssh host cat /x",
            "ssh host cat x",
        ];
        for line in lines {
            fixture.complete(line);
        }

        let logged = std::fs::read_to_string(log).expect("ssh was run");
        let listings: Vec<_> = logged
            .lines()
            .filter_map(|line| line.split(" host ").nth(1))
            .collect();
        assert_eq!(
            listings,
            [
                "ls -1Ap -- 'dir/'",
                "ls -1Ap -- 'my dir/'",
                "ls -1Ap -- 'it'\\''s/'",
                "ls -1Ap -- ~/'sub/'",
                "ls -1Ap -- ~/''",
                "ls -1Ap -- '/'",
                "ls -1Ap -- '.'",
            ]
        );
    }

    /// Whatever goes wrong on the way to the host, there is nothing to complete: not the local
    /// files, not the local commands.
    #[rstest]
    #[case::refused("exit 255")]
    #[case::no_output("true")]
    fn a_failing_ssh_offers_nothing(#[case] behaviour: &str) {
        let (fixture, _) = fixture_with_ssh(behaviour);

        for line in [
            "ssh host fo",
            "ssh host gi",
            "ssh host cat no",
            "ssh host cat do",
        ] {
            assert!(fixture.complete(line).is_empty(), "{line:?}");
        }
    }

    /// The options and values before the destination, and the destination itself, are not the
    /// remote command, so ssh is not run for them.
    #[rstest]
    #[case::option_value("ssh -p ")]
    #[case::option("ssh -")]
    #[case::cluster_value("ssh -tl ")]
    #[case::host("ssh ho")]
    #[case::not_ssh("scp host fo")]
    fn only_the_remote_command_is_asked_of_the_host(#[case] line: &str) {
        let (fixture, log) = fixture_with_ssh(HOST);
        fixture.complete(line);

        assert!(!log.exists(), "{line:?} ran ssh");
    }
}

/// `env -` starts with an empty environment, like `-i`: a lone `-` is offered once a dash is
/// typed, never in place of the command.
#[test]
fn env_offers_a_lone_dash_only_after_a_dash() {
    let fixture = Fixture::new("");

    let empty = values(&fixture.complete("env "));
    assert!(!empty.iter().any(|value| value == "-"), "{empty:?}");
    let dashed = values(&fixture.complete("env -"));
    assert!(dashed.iter().any(|value| value == "-"), "{dashed:?}");
    let after = values(&fixture.complete("env - gi"));
    assert_eq!(after, [program("git"), program("gitk")]);
}
