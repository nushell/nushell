//! The commands an `extern` reads its values from: what they are told of the line, where they
//! run, and what the shell makes of an answer that is empty, an error, or not what was asked.

use super::shell::{Shell, marked};
use nu_cli::SuggestionKind;
use rstest::rstest;

fn shell(spec: &str) -> Shell {
    Shell::new().by_prefix().with_source(spec)
}

/// A command that is read from is given the flags of the line that it has itself, and the
/// word, the place and the line when it asks for them.
#[rstest]
#[case::no_flag("files ⌶", &["staged-false.source-none"])]
#[case::a_switch("files --staged ⌶", &["staged-true.source-none"])]
#[case::a_flag_by_its_letter("files -s HEAD ⌶", &["staged-false.source-HEAD"])]
#[case::the_word_the_place_and_the_line("words a b⌶", &["b-words.a.b-9"])]
#[case::the_words_as_they_are_written("raw -vp 22 h ls x⌶", &["x-raw.-vp.22.h.ls.x-17"])]
#[case::the_words_of_a_program_that_is_run_as_one("^words a b⌶", &["b-words.a.b-10"])]
#[case::a_word_it_filters_by("tokens an⌶", &["banana"])]
#[case::a_word_that_looks_like_a_flag("tokens -das⌶", &["-dashed"])]
#[case::a_word_that_nothing_has("tokens zzz⌶", &[])]
fn a_command_that_is_read_from_is_told_of_the_line(#[case] line: &str, #[case] offers: &[&str]) {
    shell(
        "def staged-files [--staged, source?: string] {
             [$'staged-($staged).source-($source | default none)']
         }
         extern files [...files: string@staged-files.value, --staged(-S), --source(-s): string]
         def said [token: record, place: record, buffer: string] {
             [$\"($token.text)-($place.command | str join '.')-($buffer | str length)\"]
         }
         extern words [...words: string@said.value]
         extern raw [--verbose(-v), --port(-p): int, host: string, ...rest: string@said.value]
         def fruit [token: record] {
             [apple banana -dashed] | where ($it | str contains ($token.text | str trim -c '-'))
         }
         extern tokens [-v, item: string@fruit.value]",
    )
    .at(line)
    .lists(offers);
}

/// The arguments that were given are told by the names the command gives them: positionals in
/// their order, flags by their long name, and the word at the cursor is not one of them yet.
#[rstest]
#[case::none("argcmd ⌶", "{}")]
#[case::a_positional_that_is_typed("argcmd one tw⌶", "{first: one}")]
#[case::a_rest_that_is_typed("argcmd one two thr⌶", "{first: one, second: two}")] // spellchecker:disable-line
#[case::a_flag_that_is_typed("argcmd one --long va⌶", "{first: one}")]
#[case::flags_between_positionals(
    "argcmd one -l v -a two ⌶",
    "{first: one, long: v, all: true, second: two}"
)]
#[case::all_of_them(
    "argcmd one two three four --long v -s 1 --all ⌶",
    r#"{first: one, second: two, long: v, s: "1", all: true, rest: [three, four]}"#
)]
#[case::code_that_was_not_run(
    "argcmd one (ls | length) ⌶",
    r#"{first: one, second: "(ls | length)"}"#
)]
fn the_arguments_that_were_given_are_told_by_name(#[case] line: &str, #[case] told: &str) {
    shell(
        "def told [place: record] {
             {options: {filter: false}, completions: [($place.arguments | to nuon)]}
         }
         def argcmd [
             first: string@told, second?: string@told, ...rest: string@told,
             --long(-l): string@told, -s: string@told, --all(-a)
         ] {}",
    )
    .at(line)
    .lists(&[told]);
}

/// A program is given words, so its completer is told what the declaration makes of the words
/// before the cursor: a value as it is written, a flag that may be given again as a list, and
/// letters in a cluster as the flags they are. The completer of one argument and the completer
/// of the whole command are told the same.
#[rstest]
#[case::nothing("prog ⌶", "positional 0 string {}")]
#[case::flags_before_the_first_word(
    "prog -p 22 -i k1 -i k2 -t host cat fo⌶", // spellchecker:disable-line
    "positional 2 string {port: 22, i: [k1, k2], t: true, destination: host, command: [cat]}"
)]
#[case::letters_in_a_cluster(
    "prog -tp22 host cat fo⌶", // spellchecker:disable-line
    "positional 2 string {t: true, port: 22, destination: host, command: [cat]}"
)]
#[case::a_value_that_is_attached(
    "prog --port=22 host ⌶",
    "positional 1 string {port: 22, destination: host}"
)]
#[case::the_value_of_a_flag("prog host -p ⌶", "flag-value port int {destination: host}")]
#[case::a_flag_that_is_given_again(
    "prog host --opt a --opt ⌶",
    "flag-value opt string {destination: host, opt: [a]}"
)]
#[case::code_that_was_not_run("prog (hostname) ⌶", "positional 1 string {destination: (hostname)}")]
#[case::a_word_in_quotes("prog 'my host' ⌶", "positional 1 string {destination: my host}")]
#[case::words_after_the_end_of_flags("prog -- -t ⌶", "positional 1 string {destination: -t}")]
fn a_program_is_told_its_arguments_as_its_declaration_reads_them(
    #[values("prog", "whole")] program: &str,
    #[case] line: &str,
    #[case] told: &str,
) {
    shell(
        "def told [place: record] {
             let at = $place.index? | default $place.flag?
             let given = $place.arguments | items {|name, value|
                 $'($name): ' + ($value | describe | if $in =~ list { $'[($value | str join \', \')]' } else { $'($value)' })
             }
             {options: {filter: false}, completions: [
                 $\"($place.kind) ($at) ($place.shape?) {($given | str join ', ')}\"
             ]}
         }
         extern prog [
             destination?: string@told, ...command: string@told,
             --port(-p): int@told, -i*: path, -t, --opt(-o)*: string@told
         ]
         @complete told
         extern whole [
             destination?: string, ...command: string, --port(-p): int, -i*: path, -t, --opt(-o)*: string
         ]",
    )
    .at(&line.replace("prog", program))
    .lists(&[told]);
}

/// A command is read in the directory that a flag of the line names.
#[test]
fn a_command_is_read_in_the_directory_the_line_names() {
    let shell = shell(
        "def here [] { [($env.PWD | path basename)] }
         extern tool [-C: directory@cwd]
         extern 'tool add' [...files: string@here.value]
         extern ls2 [-C: directory@cwd, ...files: path]",
    )
    .with_files(&["sub/", "sub/inner.txt"]);
    let sub = shell.here().join("sub");
    shell
        .at(&format!("tool -C {} add ⌶", sub.display()))
        .lists(&["sub"]);
    shell.at("tool add ⌶").lists(&["here"]);
    // As Tab leaves a directory's name, with a separator after it.
    shell.at("ls2 -C sub/ ⌶").lists(&["inner.txt"]);
}

/// What a command answers with is offered as it is: a list for a flag that takes several is
/// offered one by one, a record brings its own options, and nothing is nothing, with no files
/// in its place.
#[rstest]
#[case::one_of_a_list("label --label bug,he⌶", &["'bug,help wanted'"])]
#[case::a_list_beside_a_record("mode ⌶", &["from-list"])]
#[case::a_record_in_its_own_order("mode --mode ⌶", &["main", "other"])]
#[case::nothing_for_a_positional("nothing ⌶", &[])]
#[case::nothing_for_a_flag("nothing --tag ⌶", &[])]
#[case::a_command_named_like_another("lenght m⌶", &["main"])] // spellchecker:disable-line
fn an_answer_is_offered_as_it_is(#[case] line: &str, #[case] offers: &[&str]) {
    shell(
        "def labels [] { [bug 'help wanted'] }
         extern label [--label: list<string@labels.value>]
         def modes [] { {options: {sort: false}, completions: [main {value: other, description: d}]} }
         extern mode [target?: string@[from-list], --mode: string@modes]
         def none [] { [] }
         extern nothing [x: any@none, --tag: string@none]
         extern lenght [target: string@[main]]", // spellchecker:disable-line
    )
    .with_files(&["notes.txt"])
    .at(line)
    .lists(offers);
}

/// A completer answers alike for a command of the shell and for a program. Its record says in
/// what order its list is offered and whether and how the shell narrows it, and a completer
/// that asks for the word narrows its own list.
#[rstest]
#[case::in_its_own_order("tool --unsorted ⌶", &["zeta", "alpha", "mid"])]
#[case::not_narrowed("tool --unfiltered q⌶", &["zeta", "alpha", "mid"])]
#[case::by_the_case_of_letters("tool --cased z⌶", &["zeta"])]
#[case::narrowed_by_the_shell("tool --plain et⌶", &[])]
#[case::narrowed_by_itself("tool --inside et⌶", &["zeta"])]
#[case::narrowed_by_itself_in_a_record("tool --inside-record et⌶", &["zeta"])]
fn a_completer_answers_alike_for_a_command_and_a_program(
    #[values(("def", " {}"), ("extern", ""))] declared: (&str, &str),
    #[case] line: &str,
    #[case] offers: &[&str],
) {
    let (keyword, body) = declared;
    shell(&format!(
        "def unsorted [] {{ {{options: {{sort: false}}, completions: [zeta alpha mid]}} }}
         def unfiltered [] {{ {{options: {{filter: false}}, completions: [zeta alpha mid]}} }}
         def cased [] {{ {{options: {{case_sensitive: true}}, completions: [Zeta zeta]}} }}
         def plain [] {{ [zeta alpha mid] }}
         def inside [token: record] {{ [zeta alpha mid] | where $it =~ $token.text }}
         def inside-record [token: record] {{ {{completions: (inside $token)}} }}
         {keyword} tool [
             --unsorted: string@unsorted, --unfiltered: string@unfiltered, --cased: string@cased,
             --plain: string@plain, --inside: string@inside, --inside-record: string@inside-record
         ]{body}"
    ))
    .at(line)
    .lists(offers);
}

/// A command is read once for a word, whatever it answers with.
#[rstest]
fn a_command_is_read_once_for_a_word(
    #[values("[a b]", "{completions: [a b]}", "{message: 'not now'}", "null")] answer: &str,
) {
    let shell = shell(&format!(
        "def counted [] {{ 'read ' | save --append reads; {answer} }}
         extern once [x: string@counted]"
    ));
    shell.at("once ⌶");
    let reads = std::fs::read_to_string(shell.here().join("reads")).unwrap_or_default();
    assert_eq!(reads, "read ");
}

/// Where there is nothing to offer the shell says why, in the words of the command if it has
/// any: its message, its error, or what its name says it lists.
#[rstest]
#[case::what_its_name_says("tm --empty ⌶", Some("no tmux sessions"))]
#[case::its_message("tm --message ⌶", Some("start tmux first"))]
#[case::its_error("tm --error ⌶", Some("no server running"))]
#[case::nothing_when_it_offers("tm --ok ⌶", None)]
#[case::the_message_of_a_completer("custom --message ⌶", Some("start tmux first"))]
#[case::the_error_of_a_completer("custom --error ⌶", Some("no server running"))]
fn the_shell_says_why_there_is_nothing(#[case] line: &str, #[case] said: Option<&str>) {
    let asked = shell(
        "def tmux-sessions [] { [] }
         def ok-sessions [] { [work play] }
         def failing [] { error make {msg: 'no server running'} }
         def telling [] { {completions: [], message: 'start tmux first'} }
         extern tm [
             --empty: string@tmux-sessions, --ok: string@ok-sessions,
             --error: string@failing, --message: string@telling
         ]
         def custom [--message: string@telling, --error: string@failing] {}",
    )
    .at(line);
    match (said, asked.message.as_deref()) {
        (None, message) => assert_eq!(message, None, "{asked:?}"),
        (Some(said), message) => {
            asked.offers(&[]);
            assert!(message.is_some_and(|m| m.contains(said)), "{message:?}");
        }
    }
}

/// What became of a command that was read is told apart: it had nothing, it could not be run,
/// or it answered with something else than was asked for. A program that is missing is not
/// looked for by the hook that runs when a command is not found.
#[rstest]
#[case::it_had_nothing("verdict -t ⌶", "empty(empty)")]
#[case::it_could_not_be_run("verdict -f ⌶", "empty(unavailable)")]
#[case::it_has_no_such_column("verdict -w ⌶", "opaque(no-column:wrong-schema)")]
fn what_became_of_a_command_is_told_apart(#[case] line: &str, #[case] verdict: &str) {
    let shell = shell(
        "$env.config.hooks.command_not_found = {|cmd| 'ran' | save --force hook-ran; null }
         def guarded []: nothing -> table<session: string> {
             try { ^definitely-missing-program | complete; [] } catch { [] }
         }
         def missing []: nothing -> table<session: string> {
             ^definitely-missing-program list | lines | wrap session
         }
         def wrong-schema [] { [[other]; [val]] }
         extern verdict [
             -t: string@guarded.session, -f: string@missing.session, -w: string@wrong-schema.session
         ]",
    );
    let (line, cursor) = marked(line);
    assert_eq!(
        shell.eval(&format!(
            "debug complete r#'{line}'# --cursor {cursor} | get declared.sections.0.verdict"
        )),
        verdict
    );
    assert!(!shell.here().join("hook-ran").exists());
}

/// The offers of a command are a section of their own in a menu, named as the command is; and
/// the shell tells how many it read when it is asked why.
#[test]
fn what_was_read_is_named_after_the_command() {
    let shell = shell(
        "def ok-sessions [] { [work play] }
         extern tm [--ok: string@ok-sessions]",
    );
    let offers = shell.detailed("tm --ok ⌶");
    let sections: Vec<_> = offers
        .iter()
        .map(|offer| offer.detail.section.as_deref())
        .collect();
    assert_eq!(sections, [Some("ok-sessions"); 2]);
    let why = shell.eval(
        "debug complete r#'tm --ok '# --cursor 8 | get declared.sections.0 | $'($in.verdict) ($in.count)'",
    );
    assert_eq!(why, "offered 2");
}

/// A command of a program is offered as the command it is declared as, which a menu reads the
/// examples and the parameters of.
#[test]
fn a_command_of_a_program_is_offered_as_what_declares_it() {
    let offers = shell("extern vcs []\nextern 'vcs commit(ci)' []").detailed("vcs ⌶");
    let kinds: Vec<_> = offers.iter().map(|offer| &offer.detail.kind).collect();
    assert!(
        matches!(kinds[..], [Some(SuggestionKind::Command(_, Some(_)))]),
        "{kinds:?}"
    );
}

/// A constant record is a table of values and what each means: `{fast: "…"}` is short for
/// `[[value description]; [fast "…"]]`.
#[test]
fn a_record_constant_offers_its_keys_with_their_descriptions() {
    Shell::new()
        .by_prefix()
        .with_source(
            "const MODES = {fast: 'Quick and rough', slow: 'Careful'}
             extern tool [--mode: string@$MODES, --level: string@$MODES.value]",
        )
        .at("tool --mode ⌶")
        .describes(&[("fast", "Quick and rough"), ("slow", "Careful")]);
}

/// A value of a type that names no source is the user's to write: nothing is offered for it,
/// unless the command has a completer of its own, which is asked instead. One with no type offers
/// files.
#[rstest]
#[case::a_string("tool --name ⌶", &[])]
#[case::an_int("tool --count ⌶", &[])]
#[case::untyped("tool ⌶", &["notes.txt"])]
#[case::a_string_of_a_command_with_a_completer("whole --name ⌶", &["everything"])]
fn a_typed_value_is_the_users_to_write(#[case] line: &str, #[case] offers: &[&str]) {
    Shell::new()
        .by_prefix()
        .with_files(&["notes.txt"])
        .with_source(
            "def everything [] { [everything] }
             extern tool [--name: string, --count: int, target?]
             @complete everything
             extern whole [--name: string]",
        )
        .at(line)
        .offers(offers);
}

/// What completes a command answers beside its subcommands: `cargo ` lists the subcommands it
/// declares and the ones its `@complete` finds.
#[test]
fn a_commands_completer_answers_beside_its_subcommands() {
    Shell::new()
        .by_prefix()
        .with_source(
            "def plugins [spans: list<string>] { [nextest] }
             @complete plugins
             extern carg [...args: string]
             extern 'carg build' [--release]",
        )
        .at("carg ⌶")
        .offers(&["build", "nextest"]);
}
