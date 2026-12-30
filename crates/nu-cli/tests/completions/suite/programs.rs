//! Completions that run a program: `ssh` of the standard library, which asks the host a line
//! names for its commands and files, and a declaration whose values a program prints.
//!
//! The programs are scripts on the `PATH` of the shell, which holds nothing else: no test here
//! reaches a network, and the `ssh` that is run is the one written here.

#![cfg(unix)]

use super::shell::Shell;
use nu_utils::time::Instant;
use rstest::rstest;
use std::{fs, path::PathBuf, thread, time::Duration};

/// The directory above the one a script is in, as the script says it: where a program of a
/// [`Shell`] writes what a test reads, beside the directory the shell is in.
const BESIDE: &str = "${0%/bin/*}";

/// A shell with `ssh` of the standard library, and an `ssh` on its `PATH` that writes its
/// arguments to the file given back, a line for each time it is run. The host it reaches has
/// the commands `foo` and `fob` and the files `etc/` and `motd`; `down` cannot be reached.
fn ssh() -> (Shell, PathBuf) {
    let script = format!(
        r#"printf '%s\n' "$*" >> "{BESIDE}/ssh.log"
        case "$*" in
            *' down '*) exit 255 ;;
            *'ls -1Ap'*) printf '%s\n' etc/ motd ;;
            *compgen*) printf '%s\n' foo fob foo ;;
        esac"#
    );
    let shell = Shell::new()
        .with_files(&["local.txt"])
        .with_script("ssh", &script)
        .with_std()
        .with_source("use std/completions *")
        .with_wrappers()
        .by_prefix();
    let log = shell.here().with_file_name("ssh.log");
    (shell, log)
}

/// What `ssh` was run with, a line for each time, since `asked` was last called.
fn asked(log: &PathBuf) -> Vec<String> {
    let lines = fs::read_to_string(log).unwrap_or_default();
    let _ = fs::remove_file(log);
    lines.lines().map(str::to_owned).collect()
}

/// What follows the destination is a command line on the host, and is completed there:
/// wherever the options of `ssh` are, and however the command is wrapped.
#[rstest]
// spellchecker:off
#[case::after_the_host("ssh host fo⌶")]
#[case::after_options_and_their_values("ssh -p 2222 -i key -o X=y host fo⌶")]
#[case::after_a_value_that_is_attached("ssh -p2222 host fo⌶")]
#[case::after_an_option_that_follows_the_host("ssh host -t fo⌶")]
#[case::for_a_user_of_the_host("ssh me@host fo⌶")]
#[case::after_wrappers_on_the_host("ssh host sudo env A=1 fo⌶")]
#[case::in_a_pipeline("echo hi | ssh host fo⌶")]
#[case::run_as_a_program("^ssh host fo⌶")]
#[case::in_a_string("ssh host 'fo⌶")]
#[case::after_a_command_of_a_string("ssh host 'sudo fo⌶'")]
fn a_command_of_the_host_is_completed_on_the_host(#[case] line: &str) {
    let (shell, _) = ssh();
    shell.at(line).offers(&["fob", "foo"]).replaces("fo");
    // spellchecker:on
}

/// An argument of a command on the host is a file of the host, and none of this machine. What
/// begins with a dash after the command is an option of the command, and none of `ssh`.
#[rstest]
#[case::a_directory("ssh host ls -la et⌶", &["etc/"])]
#[case::a_file("ssh host cat mo⌶", &["motd"])]
#[case::a_file_of_this_machine("ssh host cat lo⌶", &[])]
fn an_argument_is_a_file_of_the_host(#[case] line: &str, #[case] offers: &[&str]) {
    let (shell, _) = ssh();
    shell.at(line).offers(offers);
}

/// Until the destination is typed there is no host to ask, and the value of an option of `ssh`
/// is not a command of the host.
#[rstest]
fn no_host_is_asked_before_one_is_named(
    #[values("ssh -p ⌶", "ssh -⌶", "ssh -tl ⌶", "ssh host -p ⌶", "ssh host -⌶")] line: &str,
) {
    let (shell, log) = ssh();
    shell.at(line);
    assert_eq!(asked(&log), [""; 0], "`{line}` ran ssh");
}

/// The host is asked as the line connects to it: with the options that choose the connection,
/// in the order they are first given, without the others, and never waiting to be answered.
#[test]
fn the_host_is_asked_as_the_line_connects_to_it() {
    let (shell, log) = ssh();
    shell.at("ssh -v -t -p 2222 -i key -J jump -o X=y -i other -F cfg -l me host fo⌶"); // spellchecker:disable-line
    assert_eq!(
        asked(&log),
        [
            "-n -o BatchMode=yes -o ConnectTimeout=3 -p 2222 -i key -i other -J jump -o X=y \
             -F cfg -l me host bash -c 'compgen -c' 2>/dev/null || sh -c 'IFS=:; for d in \
             $PATH; do ls -1 \"$d\"; done' 2>/dev/null"
        ]
    );
}

/// The directory that is listed is written for the shell of the host, which is not this one:
/// quoted whole, but for a `~` it begins with, which that shell is to expand.
#[rstest]
#[case::no_directory("x⌶", "'.'")]
#[case::a_directory("dir/x⌶", "'dir/'")]
#[case::a_space("`my dir/x⌶", "'my dir/'")]
#[case::a_quote("\"it's/x⌶", r"'it'\''s/'")]
#[case::the_root("/x⌶", "'/'")]
#[case::the_home_directory("~/x⌶", "~/''")]
#[case::under_the_home_directory("~/sub/x⌶", "~/'sub/'")]
fn a_directory_is_written_for_the_shell_of_the_host(#[case] typed: &str, #[case] listed: &str) {
    let (shell, log) = ssh();
    shell.at(&format!("ssh host cat {typed}"));
    let asked = asked(&log);
    let command = asked.first().and_then(|line| line.split(" host ").nth(1));
    assert_eq!(command, Some(format!("ls -1Ap -- {listed}").as_str()));
}

/// A host that cannot be reached has nothing to offer, and what is on this machine is not
/// offered in its place.
#[rstest]
fn a_host_that_cannot_be_reached_offers_nothing(
    #[values("ssh down fo⌶", "ssh down cat lo⌶")] line: &str, // spellchecker:disable-line
) {
    let (shell, _) = ssh();
    shell.at(line).offers(&[]);
}

/// A completer that hands back what a parameter is given names the parameter, and reads no
/// line to find where its words begin: a command of the shell and a program alike.
#[rstest]
#[case::a_program("extern wrap [--quiet(-q), target: string, ...command: string@the-rest]")]
#[case::a_command(
    "def --wrapped wrap [--quiet(-q), target: string, ...command: string@the-rest] {}"
)]
fn the_words_of_a_parameter_are_handed_back_by_its_name(
    #[case] declared: &str,
    #[values(
        "wrap host prog --q⌶",
        "wrap -q host prog --q⌶",
        "wrap   host   prog   --q⌶",
        "wrap 'my host' prog --q⌶",
        "ls | wrap host prog --q⌶"
    )]
    line: &str,
) {
    Shell::new()
        .with_source(&format!(
            "def the-rest [] {{ {{delegate: {{from: command}}}} }}
             extern prog [--alpha, --quick]
             {declared}"
        ))
        .at(line)
        .offers(&["--quick"]);
}

/// The first word of a parameter is handed back as the others are: it is the command of the
/// line it begins.
#[test]
fn the_first_word_of_a_parameter_begins_the_line_handed_back() {
    Shell::new()
        .with_programs(&["prog", "other"])
        .with_source(
            "def the-rest [] { {delegate: {from: command}} }
             extern wrap [target: string, ...command: string@the-rest]",
        )
        .by_prefix()
        .at("wrap host pr⌶")
        .offers(&["prog"]);
}

/// A name that is no parameter of the command hands nothing back, and the line is completed as
/// if the completer had declined.
#[test]
fn a_parameter_the_command_does_not_have_hands_nothing_back() {
    Shell::new()
        .with_files(&["notes.txt"])
        .with_source(
            "def the-rest [] { {delegate: {from: nothing-of-the-kind}} }
             extern wrap [target: string, ...command: path@the-rest]",
        )
        .at("wrap host no⌶")
        .offers(&["notes.txt"]);
}

/// A program that does not end is ended, with what it started, once nothing wants what it
/// prints: the run that reads it would wait for good, and keep others from running.
#[test]
fn a_program_nothing_waits_for_is_ended() {
    // What the program starts is started before the program says it runs: one that is being
    // started as the two are ended is left behind, until the run is stopped again.
    let hang = format!(r#"/bin/sleep 600 & echo $$ > "{BESIDE}/pid"; wait"#);
    let shell = Shell::new().with_script("hang", &hang).with_source(
        "def hung [] { ^hang | lines }
             extern prog [first: string@hung, second: string]",
    );
    let started = shell.here().with_file_name("pid");
    let pid = || {
        fs::read_to_string(&started)
            .ok()?
            .trim()
            .parse::<i32>()
            .ok()
    };
    let mut session = shell.session();
    session.shows("prog ⌶", || pid().is_none());
    let pid = pid().expect("the program was started");

    session.shows("prog x ⌶", || true);
    // A program that is run for a completion leads a group, which what it starts is in. The
    // group is gone once each of them has ended and has been waited for.
    // SAFETY: a signal that is none is sent to nothing; it asks if there is a process to send to.
    let gone = || unsafe { libc::kill(-pid, 0) } == -1;
    // A run is ended ten seconds after it starts, whoever waits for it: the group is to be
    // gone well before that, for the line that was left.
    let waited = Instant::now();
    while !gone() && waited.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(5));
    }
    let ended = gone();
    // SAFETY: the group is one this test started, which a test that fails is not to leave.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    assert!(
        ended,
        "`hang` went on after the line it was run for was left"
    );
}

/// A declaration reads its values from a command that runs a program, and filters the rows it
/// prints by their columns.
#[rstest]
#[case::a_column_of_what_it_prints("git switch ⌶", &["feat/ui", "main"])]
#[case::lines("git push ⌶", &["origin", "upstream"])]
#[case::after_another("git push origin ⌶", &["feat/ui", "main"])]
#[case::chosen_by_a_flag_of_the_command("git restore --staged ⌶", &["staged.rs"])]
#[case::without_the_flag("git restore ⌶", &["src/lib.rs", "untracked.rs"])]
#[case::after_a_separator("git checkout main -- ⌶", &["src/lib.rs", "untracked.rs"])]
fn a_declaration_reads_what_a_program_prints(#[case] line: &str, #[case] offers: &[&str]) {
    Shell::new()
        .with_script(
            "git",
            r"case $1 in
                refs) printf '%s\t%s\n' main branch feat/ui branch origin/main remote ;;
                remotes) printf '%s\n' origin upstream ;;
                status) printf '%s\n' ' M src/lib.rs' 'M  staged.rs' ' M untracked.rs' ;;
            esac",
        )
        .with_source(
            r#"def git-refs [] { ^git refs | lines | parse "{name}\t{kind}" }
            def git-remotes [] { ^git remotes | lines }
            def git-dirty [--staged] {
                let mark = if $staged { "M " } else { " M" }
                ^git status | lines | where ($it | str starts-with $mark) | str substring 3..
            }
            extern git [-C: directory]
            extern "git switch" [branch: string@git-refs.name(kind: branch)]
            extern "git checkout" [ref?: string@git-refs.name -- ...files: string@git-dirty]
            extern "git push" [remote: string@git-remotes, branch: string@git-refs.name(kind: branch)]
            extern "git restore" [--staged(-S), ...files: string@git-dirty]"#,
        )
        .at(line)
        .offers(offers);
}
