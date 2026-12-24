//! A line that a completer hands back: `{delegate: {from: 5}}` has the rest of the line
//! completed as a command line of its own, and closures it gives stand in for this machine.

use super::{
    laws,
    shell::{CURSOR, Shell, program},
};
use proptest::{collection::vec, sample::select};
use rstest::rstest;
use std::fs;

/// A shell whose completer hands what follows `xcmd ` back, as a line for a machine that has
/// the commands `foo` and `fob` and these files: `etc/hosts`, `etc/ssh/`, `banner`, `my notes`.
fn remote() -> Shell {
    Shell::new()
        .with_files(&["notes.txt", "docs/"])
        .with_source(
            r#"$env.config.completions.external.enable = true
        $env.config.completions.external.completer = {|words|
            {delegate: {
                from: 5
                paths: {|dir|
                    match $dir {
                        "." => ["etc/", "banner", "my notes"]
                        "etc/" => ["hosts", "ssh/"]
                        _ => (error make {msg: "no such directory"})
                    }
                }
                commands: {|| ["foo", "fob"] }
            }}
        }"#,
        )
}

/// What is on the other machine is offered, and nothing of this one.
#[rstest]
#[case::its_commands("xcmd fo⌶", &["fob", "foo"])] // spellchecker:disable-line
#[case::its_files("xcmd cat ba⌶", &["banner"])] // spellchecker:disable-line
#[case::in_its_directories("xcmd cat etc/ho⌶", &["etc/hosts"])]
#[case::after_a_wrapper("xcmd sudo cat etc/ss⌶", &["etc/ssh/"])]
#[case::a_name_quoted_for_both_shells("xcmd cat my⌶", &["`'my notes'`"])]
#[case::a_file_of_this_machine("xcmd cat notes.⌶", &[])]
#[case::a_directory_of_this_machine("xcmd cat do⌶", &[])]
#[case::a_directory_it_does_not_have("xcmd cat nodir/n⌶", &[])]
fn a_delegated_line_is_completed_for_the_other_machine(
    #[case] line: &str,
    #[case] offered: &[&str],
) {
    remote().at(line).offers(offered);
}

/// A shell with a file, a folder and two programs that begin with `gi`, whose completer
/// answers every line with `answer`.
fn handing_back(answer: &str) -> Shell {
    Shell::new()
        .with_wrappers()
        .with_files(&["notes.txt", "docs/"])
        .with_programs(&["git", "gitk", "grep"])
        .with_completer(&format!("{{|words| {answer}}}"))
}

/// The line that is handed back begins at a byte of the whole line, whatever is before it; and
/// it is a command line like any other, with wrappers of its own.
#[rstest]
#[case::after_the_command("xcmd gi⌶", 5)]
#[case::after_an_option("xcmd -x gi⌶", 8)]
#[case::after_a_wide_character("xcmd é gi⌶", 8)]
#[case::in_a_pipeline("pre | xcmd gi⌶", 11)]
#[case::with_a_wrapper("xcmd sudo -u root gi⌶", 5)]
#[case::with_wrappers("xcmd env A=1 timeout 5 gi⌶", 5)]
fn the_line_handed_back_begins_at_a_byte_of_the_line(#[case] line: &str, #[case] from: usize) {
    handing_back(&format!("{{delegate: {{from: {from}}}}}"))
        .at(line)
        .lists(&[&program("git"), &program("gitk")])
        .replaces("gi");
}

/// A command of the shell may hand the rest of its line back as a completer does; the flags
/// offered there are those of the command the rest is, and none of its own.
#[test]
fn a_flag_of_a_line_handed_back_is_of_its_command() {
    Shell::new()
        .with_source(
            "def the-rest [buffer: string] {
                 {delegate: {from: (($buffer | str index-of ' ' --utf-8-bytes) + 1)}}
             }
             extern wrap [--quiet, ...command: string@the-rest]
             extern prog [--alpha, --quick]",
        )
        .at("wrap prog --q⌶")
        .offers(&["--quick"]);
}

/// The word at the cursor is replaced whole in a line that was handed back, as in any other.
#[rstest]
fn the_word_at_the_cursor_is_replaced_whole(
    #[values("xcmd git⌶ZZ one", "xcmd git⌶ZZ", "xcmd sudo git⌶ZZ one")] line: &str,
) {
    let asked = handing_back("{delegate: {from: 5}}").at(line);
    let git = asked.offer(&program("git"));
    assert_eq!(&asked.line[git.span.clone()], "gitZZ");
}

/// An answer that hands back nothing that can be read is no answer, and the line is completed
/// as if there were no completer: an offset that is not in the line, or not a number, or in the
/// middle of a character, and closures that are none.
#[rstest]
fn an_answer_that_cannot_be_read_is_declined(
    #[values(
        "null",
        "{delegate: {from: -1}}",
        "{delegate: {from: 99999}}",
        "{delegate: {from: 8}}",
        "{delegate: {from: 9223372036854775807}}",
        "{delegate: {from: 'a'}}",
        "{delegate: {from: 1.5}}",
        "{delegate: {from: null}}",
        "{delegate: {}}",
        "{delegate: 5}",
        "{delegate: null}",
        "{delegate: {from: 5, paths: 'x'}}"
    )]
    answer: &str,
) {
    handing_back(answer).at("xcmd no⌶").lists(&["notes.txt"]);
}

/// An offset in the middle of a character is declined as well, and one at the start of the
/// line is the line.
#[test]
fn an_offset_is_a_place_between_characters() {
    handing_back("{delegate: {from: 6}}")
        .at("xcmd é no⌶")
        .lists(&["notes.txt"]);
    handing_back("{delegate: {from: 0}}").at("xcmd no⌶");
}

/// What the other machine was asked is kept while the prompt is: a directory is listed once
/// however much of a name is typed, and so are the commands.
#[test]
fn the_other_machine_is_asked_once() {
    let shell = Shell::new();
    let log = shell.here().with_file_name("asked");
    let shell = shell.with_completer(&format!(
        "{{|words| {{delegate: {{
            from: 5
            paths: {{|dir| $'paths ($dir)(char nl)' | save --append '{log}'; [etc/ banner] }}
            commands: {{|| $'commands(char nl)' | save --append '{log}'; [foo fob] }}
        }}}}}}",
        log = log.display()
    ));
    let mut session = shell.session();
    let mut asked_after = |lines: &[&str]| {
        for line in lines {
            session.at(line);
        }
        fs::read_to_string(&log).unwrap_or_default()
    };
    assert_eq!(
        asked_after(&["xcmd cat ⌶", "xcmd cat b⌶", "xcmd cat ba⌶"]), // spellchecker:disable-line
        "paths .\n"
    );
    assert_eq!(
        asked_after(&["xcmd cat etc/⌶", "xcmd f⌶", "xcmd fo⌶"]), // spellchecker:disable-line
        "paths .\npaths etc/\ncommands\n"
    );
}

/// A line that is handed back from inside a quote is written for the shell that reads the
/// quote: what that shell would split or end the quote on is escaped. It is the same line
/// where what is handed back begins with the quote.
#[rstest]
#[case::single("xcmd 'cat ⌶", &[r#"a\"b"#, r"my\ notes", "plain"])]
#[case::closed("xcmd 'cat ⌶'", &[r#"a\"b"#, r"my\ notes", "plain"])]
#[case::double("xcmd \"cat ⌶", &[r#"a\\\"b"#, r"it\\'s", r"my\\ notes", "plain"])]
fn a_line_inside_a_quote_is_written_for_the_shell_that_reads_it(
    #[values(5, 6)] from: usize,
    #[case] line: &str,
    #[case] offers: &[&str],
) {
    handing_back(&format!(
        "{{delegate: {{from: {from}, paths: {{|dir| [\"it's\", 'a\"b', 'my notes', 'plain']}}}}}}"
    ))
    .by_prefix()
    .at(line)
    .offers(offers);
}

/// What is handed back may be one path and no command line: `host:` and then a file of it.
#[rstest]
#[case::at_its_top("xcmd host:⌶", &["etc/", "motd", "`my notes`"])]
#[case::in_a_directory("xcmd host:etc/⌶", &["etc/hosts"])]
fn a_path_is_handed_back_by_itself(#[case] line: &str, #[case] offers: &[&str]) {
    handing_back(
        "{delegate: {from: 10, path: true, paths: {|dir|
            if $dir == '.' { ['etc/', 'motd', 'my notes'] } else { ['hosts'] }
        }}}",
    )
    .at(line)
    .lists(offers);
}

/// Wherever a completer says the line it hands back begins, in whatever line, the laws of an
/// answer hold: here it begins at seven tenths of the line, less two.
#[test]
fn a_line_handed_back_anywhere_keeps_the_laws() {
    #[rustfmt::skip]
    const WORDS: &[&str] = &[
        "sudo", "doas", "env", "nice", "nohup", "time", "timeout", "^watch", "xargs", "exec", "-u", "-Eu", "-",
        "--", "--user=x", "-é", "A=1", "5", "gi", "git", "é", "'q", "\"", "$x", "(", "{", "|", ";", "~/", "ls",
        "let", "xcmd",
    ];
    let shell = handing_back(
        "{delegate: {from: ((($words | str join ' ' | str length --utf-8-bytes) * 7 // 10) - 2)}}",
    );
    laws::every(
        192,
        (vec(select(WORDS), 0..9), 0usize..64, 1usize..4),
        |(words, cursor, spaces)| {
            let line = words.join(&" ".repeat(spaces));
            laws::of_an_answer(&shell.ask(&line, cursor)).map_err(|broken| broken.to_string())
        },
    );
}

/// A script written in one word, as `bash -c` takes it, is completed as the command line it is,
/// whether the word is a rest's, a flag's value or a positional.
#[rstest]
#[case::a_rest("rest 'pick ⌶")]
#[case::a_flag_value("flagged -c 'pick ⌶")]
#[case::a_positional("single 'pick ⌶")]
fn a_script_in_one_word_is_completed_as_a_command_line(#[case] line: &str) {
    Shell::new()
        .by_prefix()
        .with_source(
            "def names [] { [one two] }
             extern pick [...words: string@names]
             extern rest [...args: string@(script sh)]
             extern flagged [-c: string@(script sh)]
             extern single [script: string@(script sh)]",
        )
        .at(line)
        .offers(&["one", "two"]);
}

/// A script that Nushell runs is completed as a line of its own, in the quotes it is in.
#[rstest]
#[case::a_command("nu -c 'ls | upsert⌶'", "nu -c 'ls | upsert'")]
#[case::left_open("nu -c 'ls | upsert⌶", "nu -c 'ls | upsert")]
#[case::a_column("nu -c 'ls | get nam⌶'", "nu -c 'ls | get name'")]
#[case::an_external("nu -c 'pick tw⌶'", "nu -c 'pick two'")]
#[case::other_quotes(r#"nu -c "open 'my⌶""#, r#"nu -c "open 'my file'""#)]
#[case::a_space("nu -c 'open my⌶'", "nu -c 'open `my file`'")]
fn a_script_for_nushell_is_a_line_of_its_own(#[case] line: &str, #[case] taken: &str) {
    let asked = Shell::new()
        .by_prefix()
        .with_files(&["my file"])
        .with_source(
            "def names [] { [one two] }
             extern pick [...words: string@names]
             extern nu [-c: string@(script nu)]",
        )
        .at(line);
    let lines: Vec<String> = (asked.offers.iter())
        .map(|offer| offer.taken.replace(CURSOR, "").trim_end().to_owned())
        .collect();
    assert_eq!(lines, [taken]);
}

/// What a script is given is written for the shell that runs it, and that for the quotes the
/// script is in, which are changed where they cannot hold it.
#[rstest]
#[case::in_place("single 'pick pl⌶", "single 'pick plain")]
#[case::a_space("single 'pick my⌶", r"single 'pick my\ notes")]
#[case::a_space_in_double("single \"pick my⌶", r#"single "pick my\\ notes"#)]
#[case::a_quote_in_single("single 'pick a⌶", r#"single "pick a\\'b\\`touch\\ x\\`""#)]
#[case::a_quote_in_raw("single r#'pick a⌶", r#"single "pick a\\'b\\`touch\\ x\\`""#)]
#[case::a_quote_in_double("single \"pick a⌶", r#"single "pick a\\'b\\`touch\\ x\\`"#)]
#[case::quoted_in_the_script("single 'pick \"a⌶", r#"single "pick \"a'b\\`touch x\\`\"""#)]
#[case::left_open_in_the_script("single 'pick \"pl⌶", r#"single 'pick "plain""#)]
#[case::a_plain_function("single 'listed my⌶", r"single 'listed my\ notes")]
#[case::an_envelope("single 'enveloped my⌶", r"single 'enveloped my\ notes")]
#[case::that_narrows_itself("single 'narrowed zz⌶", r"single 'narrowed my\ notes")]
#[case::that_is_narrowed("single 'token my⌶", r"single 'token my\ notes")]
#[case::a_file("single 'cat my⌶", r"single 'cat my\ file")]
#[case::a_script_in_a_script("single \"single 'pick my⌶", r#"single "single 'pick my\\ notes'"#)]
fn what_a_script_is_given_is_written_for_its_shell(#[case] line: &str, #[case] taken: &str) {
    let asked = Shell::new()
        .by_prefix()
        .with_files(&["my file"])
        .with_source(
            "def refs [] { [[name]; [r#'a'b`touch x`'#] ['my notes'] [plain]] }
             def said [] { ['my notes'] }
             def told [] { {completions: ['my notes']} }
             def narrow [] { {completions: ['my notes'], options: {filter: false}} }
             def tokens [token] { {completions: ['my notes' plain], options: {filter: true}} }
             extern pick [ref: string@refs.name]
             extern listed [ref: string@said]
             extern enveloped [ref: string@told]
             extern narrowed [ref: string@narrow]
             extern token [ref: string@tokens]
             extern cat [file: path]
             extern single [script: string@(script sh)]",
        )
        .at(line);
    let lines: Vec<&str> = (asked.offers.iter())
        .map(|offer| offer.taken.trim_end_matches([' ', CURSOR]))
        .collect();
    assert_eq!(lines, [taken]);
}
