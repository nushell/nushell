//! What an `extern` says of a program, in its own words: values that are made of parts, tables
//! that the parts are read from, flags that are there once another was given. Each program
//! here is written for the one thing it shows.

use super::shell::{Shell, program};
use rstest::rstest;

/// A destination is `user@host:port`, each part read from a column of one table.
const SSH: &str = "
    def ssh-hosts [] { [[user host]; [alice prod] [alice dev] [bob staging]] }
    type ssh-target = [(user: string@ssh-hosts.user '@')? host: string@ssh-hosts.host (':' port: int)?]
    extern ssh [
        destination: ssh-target, -J: list<ssh-target>, -i*: path, -p: int, -v*,
        -o*: ['ControlMaster=' ControlMaster: string@[yes no ask auto autoask] | 'Compression=' Compression: bool]
    ]";

/// A codec is for a stream, which is written in the flag itself, and for a container, which is
/// the extension of the output written after it.
const FFMPEG: &str = "
    const containers = [[ext stream codec];
        [webm v libvpx-vp9] [webm a libopus] [mp4 v libx264] [mp4 a aac] [mp3 a libmp3lame]]
    def ff-codecs []: nothing -> table<ext: string, stream: string, codec: string> { $containers }
    extern 'ff-output -f mp4' [-movflags: string@[faststart frag_keyframe]]
    type ff-output = [
        ('-c:<stream: string@[v a s d]>': string@ff-codecs.codec | -f: string@[mp4 webm mp3])*
        out: [text '.' ext: string@ff-codecs.ext]
    ]
    extern ffmpeg [-i*: path, -y, ...outputs: ff-output]";

/// A program with two ways to be called, and flags whose values are lists.
const PS: &str = "
    def procs [] { [[pid user name]; [1 root init] [42 alice vim] [43 alice zsh] [77 bob top]] }
    extern ps [-e, -f, -u: list<string@procs.user>, -p: list<int@procs.pid>]
    extern ps [bundle: [(string@[a u x e f l w])+], ...pids: int@procs.pid]";

/// Flags that are there once another flag has a value.
const IPTABLES: &str = "
    def chains [] { [[table chain]; [filter INPUT] [filter OUTPUT] [nat PREROUTING]] }
    extern iptables [
        --table(-t): string@chains.table, --append(-A): string@chains.chain,
        --match(-m)*: string, --protocol(-p): string
    ]
    extern 'iptables -m state' [--state: list<string@[NEW ESTABLISHED RELATED INVALID]>]
    extern 'iptables -p tcp' [--dport: int, --sport: int]";

/// Commands the user named themselves, a flag before the command, and a flag with a `no-`.
const GIT: &str = "
    def git-refs []: nothing -> table<name: string, kind: string> {
        [[name kind]; [main branch] [dev branch] [v1.0 tag]]
    }
    def git-aliases [] { [[name expansion]; [co checkout] [sw switch]] }
    @expand git-aliases
    extern git [-C: directory, --version]
    extern 'git switch' [
        branch?: string@git-refs.name(kind: branch),
        (--create(-c): string | --detach(-d))?, --[no-]track(-t)
    ]
    extern 'git checkout' [branch?: string@git-refs.name, --force(-f)]";

/// Commands that are named by what they begin with or by another name, several on a line, and
/// values that hold themselves.
const TMUX: &str = "
    def tmux-variables [] { [pane_current_command session_name window_index pane_id] }
    type tmux-format = [(text | '#{' tmux-expr '}')*]
    type tmux-expr = string@tmux-variables | ['#{' tmux-expr '}']
                   | ['?' tmux-expr ',' tmux-format ',' tmux-format]
                   | [('==' | '!=') ':' tmux-expr ',' tmux-expr]
    def tmux-panes [] { [[session window pane]; [work 1 0] [work 2 0] [play 1 0]] }
    type tmux-target = [
        session: string@tmux-panes.session
        (':' window: string@tmux-panes.window ('.' pane: string@tmux-panes.pane)?)?
    ]
    @prefix
    extern tmux [-L: string, ...commands: string@(command --until [';'] --repeat)]
    @alias [neww]
    extern 'tmux new-window' [-d, -t: tmux-target, -F: tmux-format]
    extern 'tmux split-window' [-h, -t: tmux-target]";

/// Tables that are read with the flags of the line, and with what a part of the value says.
const CLOUD: &str = "
    def profiles [] { [[name]; [work] [home]] }
    def clusters [--profile: string] {
        if $profile == work {
            [[cluster_id state]; [c1 TERMINATED] [c2 RUNNING]]
        } else { [] }
    }
    extern databricks [--profile(-p): string@profiles.name]
    extern 'databricks clusters start' [cluster_id: string@clusters.cluster_id(state: TERMINATED)]

    def resources [--namespace: string] {
        [[namespace kind name]; [default pod web-1] [default pod web-2] [kube-system pod dns] [default svc web]]
        | where namespace == ($namespace | default default)
    }
    type kube-ref = [kind: string@resources.kind '/' name: string@resources.name]
    extern kubectl [--namespace(-n): string@[default kube-system]]
    extern 'kubectl get' [resource: kube-ref]

    def toolchains [] { [stable nightly] }
    def bins [] { [[name kind]; [app bin] [lib lib] [tool bin]] | where kind == bin | select name }
    extern cargo [+<toolchain>: string@toolchains, --verbose(-v)]
    extern 'cargo run' [--bin: string@bins.name, --release]

    def keys [file?: path] { if $file == null { [] } else { open $file | columns | wrap key } }
    type jq-filter = [(' ')* '.' key: string@keys]
    extern jq [--raw-output(-r), filter: jq-filter, file?: path]";

/// Operands that are `key=value`, and values with text that the shell would read as its own.
const WORDS: &str = "
    type dd-op = ['if=' if: path | 'of=' of: path | 'bs=' bs: string@[512 1K 4M]
                 | 'status=' status: string@[none noxfer progress]]
    extern dd [...ops: dd-op]
    type kv = [key: string '=' val: string@[a b]]
    extern kvcmd [pair: kv]
    extern braces [a: string@[foo] '{}' b: string@[bar]]
    type copy-arg = [(container: string@[web db] ':')? path: path]
    extern mycp [src: copy-arg, dst: copy-arg]
    def windows [] { [[session label]; [main win-main] [other win-other]] }
    def blocks [] { [[session label]; [main blk-main] [other blk-other]] }
    type target = string@[left right] | string@windows.label | string@blocks.label
    extern focus [--session(-s): string, target: target]";

/// An expression of its own: terms, joined or negated or in parentheses, one of which runs a
/// command that ends with a `;` or a `+`.
const FIND: &str = "
    type find-expr = [find-term (('-o' | '-a')? find-term)*]
    type find-term = ['!' find-term] | ['(' find-expr ')'] | [-name: glob] | [-type: string@[f d l]]
                   | [-newer: path] | [-exec: string@(command --until [';' '+'])] | [-print] | [-delete]
    extern find [...start: path, ...expr: find-expr]
    extern zed-tool [--flag]";

/// Positionals that may be left out, before and after flags and `--`.
const OPTIONAL: &str = "
    extern annotate [(revision: string@[main dev])? file: path]
    extern either [(rev: string@[main dev])? kind: string@[blob tree]]
    extern flags-after [(revision: string@[main dev])? -- file: path -b --root]
    extern flags-before [-b --root (revision: string@[main dev])? -- file: path]
    extern flags-between [(revision: string@[main dev])? -- -b --root file: path]
    extern log [rev?: string@[main dev] -- ...paths: path]
    extern both-rests [rev?: string@[main dev] ...pre: string@[p1 p2] -- post: string@[q1 q2] -b]
    extern mount [prog: path (-a | (file: path)+) -o -q]
    extern mount-rest [prog: path (-a | ...files: path) -o -q]
    extern done [-b --root (revision: string@[main dev])? file: path]";

fn shell(spec: &str) -> Shell {
    Shell::new().by_prefix().with_source(spec)
}

/// A value that is made of parts is completed part by part, each from where it is read.
#[rstest]
#[case::the_first_part(SSH, "ssh ali⌶", &["alice"])]
#[case::the_part_after_it(SSH, "ssh alice@⌶", &["dev", "prod"])]
#[case::in_a_list_of_them(SSH, "ssh -J bob@⌶", &["staging"])]
#[case::a_key_of_a_record(SSH, "ssh -o ControlMaster=a⌶", &["ask", "auto", "autoask"])]
#[case::a_part_before_a_slash(CLOUD, "kubectl get s⌶", &["svc"])]
#[case::a_part_after_it(CLOUD, "kubectl get pod/⌶", &["web-1", "web-2"])]
#[case::a_part_that_may_end_the_value(TMUX, "tmux neww -t ⌶", &["play", "work"])]
#[case::a_part_of_the_part_before(TMUX, "tmux neww -t work:⌶", &["1", "2"])]
#[case::a_word_the_flag_is_written_with(FFMPEG, "ffmpeg -i in.mkv -c:⌶", &["a", "d", "s", "v"])]
#[case::what_follows_free_text(FFMPEG, "ffmpeg -i in.mkv out.⌶", &["mp3", "mp4", "webm"])]
#[case::a_word_after_a_sign(CLOUD, "cargo +n⌶", &["nightly"])]
#[case::operands_with_a_key(WORDS, "dd ⌶", &["bs=", "if=", "of=", "status="])]
#[case::the_value_of_a_key(WORDS, "dd if=x status=⌶", &["none", "noxfer", "progress"])]
#[case::one_of_several_tables(WORDS, "focus --session main ⌶", &["blk-main", "left", "right", "win-main"])]
fn a_value_is_completed_part_by_part(
    #[case] spec: &str,
    #[case] line: &str,
    #[case] offers: &[&str],
) {
    shell(spec).at(line).offers(offers);
}

/// What was given narrows what is offered: a flag, a part of the same value, a flag of the
/// command above, or a word that is written later in the line.
#[rstest]
#[case::by_a_flag(PS, "ps -u alice -p ⌶", &["42", "43"])]
#[case::by_each_of_a_list(PS, "ps -u alice,bob -p ⌶", &["42", "43", "77"])]
#[case::by_a_flag_for_another_column(IPTABLES, "iptables -t nat -A ⌶", &["PREROUTING"])]
#[case::by_a_condition_on_a_column(GIT, "git switch ⌶", &["dev", "main"])]
#[case::by_no_condition(GIT, "git checkout ⌶", &["dev", "main", "v1.0"])]
#[case::by_a_flag_of_the_command_above(CLOUD, "databricks --profile work clusters start ⌶", &["c1"])]
#[case::by_a_flag_that_was_not_given(CLOUD, "databricks clusters start ⌶", &[])]
#[case::by_a_flag_and_a_part(CLOUD, "kubectl -n kube-system get pod/⌶", &["dns"])]
#[case::by_the_word_of_the_flag(FFMPEG, "ffmpeg -i in.mkv -c:a ⌶", &["aac", "libmp3lame", "libopus"])]
#[case::by_what_is_written_later(FFMPEG, "ffmpeg -i in.mkv -c:v ⌶ out.webm", &["libvpx-vp9"])]
#[case::by_the_last_extension(FFMPEG, "ffmpeg -i in.mkv -c:a ⌶ my.song.mp3 | ignore", &["libmp3lame"])]
#[case::by_a_column_of_lists(CLOUD, "cargo +nightly run --bin ⌶", &["app", "tool"])]
fn what_was_given_narrows_what_is_offered(
    #[case] spec: &str,
    #[case] line: &str,
    #[case] offers: &[&str],
) {
    shell(spec).at(line).offers(offers);
}

/// A table is read with an argument that is written after the cursor.
#[rstest]
fn a_table_is_read_with_a_later_argument(#[values("jq .⌶ ", "jq -r .⌶ ")] before: &str) {
    let shell = shell(CLOUD);
    let file = shell.write("data.json", r#"{"name": "nu", "version": 1}"#);
    shell
        .at(&format!("{before}'{}'", file.display()))
        .offers(&["name", "version"]);
}

/// The flags of a program are those of each way to call it, and those that what was given
/// brings with it.
#[rstest]
#[case::of_one_signature(SSH, "ssh -⌶", &["-J", "-i", "-o", "-p", "-v"])]
#[case::of_the_signature_with_flags(PS, "ps -⌶", &["-e", "-f", "-p", "-u"])]
#[case::of_the_other_signature(PS, "ps aux ⌶", &["1", "42", "43", "77"])]
#[case::a_value_that_brings_flags(IPTABLES, "iptables -m ⌶", &["state"])]
#[case::brought_by_a_value(IPTABLES, "iptables -p tcp --dp⌶", &["--dport"])]
#[case::not_there_without_it(IPTABLES, "iptables --dp⌶", &[])]
#[case::a_list_for_such_a_flag(
    IPTABLES,
    "iptables -m state --state NEW,⌶",
    &["ESTABLISHED", "INVALID", "RELATED"]
)]
#[case::brought_by_a_value_in_a_repeat(FFMPEG, "ffmpeg -i in.mkv -f mp4 -mov⌶", &["-movflags"])]
#[case::not_by_another_value(FFMPEG, "ffmpeg -i in.mkv -f webm -mov⌶", &[])]
#[case::with_and_without_no(GIT, "git switch -c x --⌶", &["--no-track", "--track"])]
#[case::after_a_flag_of_the_program(GIT, "git -C . switch d⌶", &["dev"])]
fn flags_follow_from_what_was_given(
    #[case] spec: &str,
    #[case] line: &str,
    #[case] offers: &[&str],
) {
    shell(spec).at(line).offers(offers);
}

/// A command of a program is named as the `extern` says: by a name the user gave it, by
/// another name of its own, or by what it begins with.
#[rstest]
#[case::with_the_names_the_user_gave(GIT, "git ⌶", &["checkout", "co", "sw", "switch"])]
#[case::by_a_name_the_user_gave(GIT, "git sw d⌶", &["dev"])]
#[case::by_a_name_for_another_command(GIT, "git co ⌶", &["dev", "main", "v1.0"])]
#[case::by_another_name_of_its_own(TMUX, "tmux neww -⌶", &["-F", "-d", "-t"])]
#[case::by_what_it_begins_with(TMUX, "tmux new-w -⌶", &["-F", "-d", "-t"])]
#[case::after_another_on_the_line(TMUX, "tmux neww -d ';' split-window -⌶", &["-h", "-t"])]
fn a_command_of_a_program_is_named_as_it_says(
    #[case] spec: &str,
    #[case] line: &str,
    #[case] offers: &[&str],
) {
    shell(spec).at(line).offers(offers);
}

/// Another name of a command is shown with the command, which is what is written; and an alias
/// of the shell for a command of the program completes as the command.
#[test]
fn another_name_is_shown_with_its_command() {
    let shell = shell(
        "extern carg [--verbose]
         @alias [c]
         extern 'carg check' []
         extern 'carg clean' []
         extern 'carg doc' []
         extern 'carg make' [--profile(-p): string@[dev release], task?: string@[build test]]
         alias makers = carg make",
    );
    let asked = shell.at("carg c⌶");
    asked.offers(&["check", "clean"]);
    assert_eq!(asked.offer("check").shown, "check (c)");

    shell.at("makers ⌶").offers(&["build", "test"]);
    shell.at("makers -p ⌶").offers(&["dev", "release"]);
}

/// A module `use`d by its name, without `*`, declares the program its extern names: `^find`
/// completes from it, and `find` stays the command it was.
#[test]
fn a_module_used_by_its_name_completes_its_program() {
    let shell = shell(
        "module find-completions { export extern find [--name: string, --maxdepth: int] }
         use find-completions",
    );
    shell.at("^find . --⌶").offers(&["--maxdepth", "--name"]);
    let builtin = shell.at("[a] | find --⌶");
    assert!(
        !builtin.values().contains(&"--name"),
        "{:?}",
        builtin.values()
    );
}

/// A value that holds values like itself is read as deep as it was written.
#[rstest]
#[case::a_name_three_deep("tmux neww -F \"#{?#{==:#{pane_c⌶", &["pane_current_command"])]
#[case::the_end_of_one("tmux neww -F '#{pane_id⌶", &["}"])]
fn a_value_that_holds_itself_is_read_as_deep_as_written(
    #[case] line: &str,
    #[case] offers: &[&str],
) {
    shell(TMUX).at(line).offers(offers);
}

/// A flag of a program is a flag of its commands when it says so, and a command that has a
/// flag of the same letter has its own.
#[rstest]
#[case::its_own_for_the_letter("kub version -v ⌶", &["client", "server"])]
#[case::the_one_of_the_program("kub version -n ⌶", &["default", "prod"])]
#[case::both_by_name("kub version --⌶", &["--namespace", "--verbose", "--version"])]
#[case::of_the_command_above("kub get pods -v ⌶", &["wide", "yaml"])]
#[case::all_of_them("kub get pods --⌶", &["--format", "--namespace", "--verbose", "--watch"])]
fn a_flag_of_the_program_is_a_flag_of_its_commands(#[case] line: &str, #[case] offers: &[&str]) {
    shell(
        "@global
         extern kub [--verbose(-v), --namespace(-n): string@[default prod]]
         @global [--format]
         extern 'kub get' [--format(-v): string@[wide yaml]]
         extern 'kub get pods' [--watch(-w)]
         extern 'kub version' [--version(-v): string@[client server]]",
    )
    .at(line)
    .offers(offers);
}

/// Flags that several types share are flags of the command once. A flag that needs another is
/// offered when the other was given, and one of a choice is not offered once the choice was
/// made; a menu that shows what cannot be taken is given those as well.
#[test]
fn flags_are_offered_when_they_can_be_taken() {
    let shell = shell(
        "type base-opts = [--quiet(-q), --color: string@[auto always never]]
         type fmt-opts = [...base-opts, (--json(-j) | --yaml)]
         type extra-opts = [...base-opts, --pretty]
         type combined-opts = [...fmt-opts, ...extra-opts]
         @requires [--pretty] [--json]
         extern mycmd [...combined-opts, --verbose]",
    );
    shell
        .at("mycmd --⌶")
        .offers(&["--color", "--json", "--quiet", "--verbose", "--yaml"]);
    shell
        .at("mycmd -j --⌶")
        .offers(&["--color", "--pretty", "--quiet", "--verbose"]);

    let mut menu = shell.session().with_unavailable();
    menu.at("mycmd --⌶").includes(&["--pretty"]);
    menu.at("mycmd -j --⌶")
        .includes(&["--pretty", "--yaml"])
        .excludes(&["--json"]);
}

/// The terms of an expression are offered wherever a term may begin, and the command a term
/// runs is completed as a command until the word that ends it.
#[test]
fn an_expression_is_completed_term_by_term() {
    const TERMS: [&str; 6] = ["-delete", "-exec", "-name", "-newer", "-print", "-type"];
    let shell = shell(FIND).with_programs(&["alpha-bin"]);
    shell.at("find . '(' -name x -o -⌶").offers(&TERMS);

    shell
        .at("find . -name x -exec ⌶")
        .includes(&[&program("alpha-bin"), "zed-tool"]);
    shell.at("find . -name x -exec zed⌶").offers(&["zed-tool"]);
    shell.at("find . -exec rm ⌶").lists(&["'{}'"]);
    shell.at("find . -exec rm '{}' ⌶").ranks(&["';'", "+"]);
    for given in ["{}", "$f"] {
        shell
            .at(&format!("find . -exec rm {given} ⌶"))
            .includes(&["';'", "+"])
            .excludes(&TERMS);
    }
    for end in ["';'", "+"] {
        shell
            .at(&format!("find . -exec rm {{}} {end} ⌶"))
            .includes(&["-name", "-print"]);
    }
}

/// Text that a value is written with is offered quoted where the shell would read it as its
/// own, and a value that was begun in a quote goes on in it.
#[rstest]
#[case::braces("braces foo ⌶", &["'{}'"])]
#[case::a_sign_after_a_word("kvcmd mykey⌶", &["'mykey='"])]
#[case::a_sign_in_a_quote("kvcmd 'mykey⌶", &["="])]
fn text_of_a_value_is_quoted_where_it_must_be(#[case] line: &str, #[case] offers: &[&str]) {
    shell(WORDS).at(line).lists(offers);
}

/// A key that takes a value is taken without a space, for the value to follow.
#[test]
fn a_key_is_taken_without_a_space() {
    assert_eq!(shell(WORDS).at("dd st⌶").taking("status="), "dd status=⌶");
}

/// A part that may be left out does not hide the path that follows it.
#[rstest]
fn a_path_is_offered_after_a_part_that_may_be_left_out(
    #[values("mycp ⌶", "mycp web:⌶", "mycp web:sam⌶")] line: &str,
) {
    shell(WORDS)
        .with_files(&["sample.txt"])
        .at(line)
        .includes(&["sample.txt"]);
}

/// A positional that may be left out is offered together with the one after it, until it was
/// given or a `--` says that what follows is the rest.
#[rstest]
#[case::at_first("annotate ⌶", true)]
#[case::once_given("annotate main ⌶", false)]
#[case::with_flags_after_it("flags-after ⌶", true)]
#[case::after_a_flag_written_after_it("flags-after -b ⌶", true)]
#[case::given_with_flags_after_it("flags-after main ⌶", false)]
#[case::after_the_dashes("flags-after -- ⌶", false)]
#[case::with_flags_before_it("flags-before ⌶", true)]
#[case::after_a_flag_written_before_it("flags-before -b ⌶", true)]
#[case::given_with_flags_before_it("flags-before main ⌶", false)]
#[case::after_the_dashes_with_flags_before("flags-before -- ⌶", false)]
#[case::with_flags_between("flags-between ⌶", true)]
#[case::after_a_flag_written_between("flags-between -b ⌶", true)]
#[case::given_with_flags_between("flags-between main ⌶", false)]
#[case::after_the_dashes_with_flags_between("flags-between -- ⌶", false)]
#[case::before_a_rest("log main ⌶", false)]
#[case::in_a_rest_after_dashes("log main -- ⌶", false)]
#[case::a_file_that_repeats("mount x ⌶", false)]
#[case::after_files_that_repeat("mount x f1 f2 ⌶", false)]
#[case::a_rest_in_a_choice("mount-rest x ⌶", false)]
#[case::after_a_rest_in_a_choice("mount-rest x f1 f2 ⌶", false)]
fn a_positional_that_may_be_left_out_is_offered_with_the_next(
    #[case] line: &str,
    #[case] revisions: bool,
) {
    let asked = shell(OPTIONAL).with_files(&["sample.txt"]).at(line);
    asked.includes(&["sample.txt"]);
    if revisions {
        asked.includes(&["main", "dev"]);
    } else {
        asked.excludes(&["main", "dev"]);
    }
}

/// What is offered around positionals that may be left out: either, the rest before a `--` and
/// the one after, and flags wherever they were written.
#[rstest]
#[case::either_positional("either ⌶", &["blob", "dev", "main", "tree"])]
#[case::the_one_before_two_rests("both-rests ⌶", &["dev", "main"])]
#[case::the_rest_before_the_dashes("both-rests main ⌶", &["p1", "p2"])]
#[case::the_one_after_the_dashes("both-rests -- ⌶", &["q1", "q2"])]
#[case::flags_written_after("flags-after -⌶", &["--root", "-b"])]
#[case::flags_written_before("flags-before -⌶", &["--root", "-b"])]
#[case::flags_written_between("flags-between -⌶", &["--root", "-b"])]
#[case::flags_after_one_of_a_choice("mount x -a ⌶", &["-o", "-q"])]
#[case::those_left_after_one_of_a_choice("mount x -o -a ⌶", &["-q"])]
#[case::flags_after_the_other_choice("mount x f1 -⌶", &["-o", "-q"])]
#[case::flags_after_a_choice_with_a_rest("mount-rest x -a ⌶", &["-o", "-q"])]
#[case::those_left_with_a_rest("mount-rest x -o -a ⌶", &["-q"])]
#[case::flags_after_a_rest("mount-rest x f1 -⌶", &["-o", "-q"])]
#[case::flags_once_every_positional_was_given("done main README.md ⌶", &["--root", "-b"])]
#[case::nothing_for_one_positional_too_many("done main README.md extra⌶", &[])]
fn what_is_left_to_give_is_offered(#[case] line: &str, #[case] offers: &[&str]) {
    shell(OPTIONAL).at(line).offers(offers);
}

/// The grammar is completed as it is written: the tables and types it may name, the columns of
/// a table, the values of a column, and the flags of the command a pattern goes on from.
#[rstest]
#[case::a_table("extern tool [b: string@git-r⌶", &["git-refs"])]
#[case::a_table_of_the_shell("extern tool [b: string@hos⌶", &["hosts"])]
#[case::a_constant("extern tool [b: string@$mo⌶", &["$modes"])]
#[case::a_type("extern tool [-J: list<ssh-⌶", &["ssh-target"])]
#[case::a_type_of_the_shell("type t = [b: quo⌶", &["quoted"])]
#[case::a_column("extern tool [b: string@git-refs.⌶", &["kind", "name"])]
#[case::a_column_in_a_pattern("extern \"git checkout <b: string@git-refs.⌶", &["kind", "name"])]
#[case::a_value_of_a_column(
    "extern tool [b: string@$modes.name(kind: ⌶",
    &["\"very quick\"", "careful"]
)]
#[case::a_flag_of_the_command(
    "extern \"iptables -⌶",
    &["--append", "--match", "--protocol", "--table", "-A", "-m", "-p", "-t"]
)]
#[case::a_flag_in_single_quotes(
    "extern 'iptables -⌶",
    &["--append", "--match", "--protocol", "--table", "-A", "-m", "-p", "-t"]
)]
fn the_grammar_is_completed_as_it_is_written(#[case] line: &str, #[case] offers: &[&str]) {
    shell(&format!(
        "{SSH}\n{GIT}\n{IPTABLES}\nconst modes = [[name kind]; [fast 'very quick'] [slow careful]]"
    ))
    .at(line)
    .offers(offers);
}

/// The shell says what it read to answer, for the one who wrote the `extern` to see why.
#[rstest]
#[case::the_table_and_what_narrowed_it(
    FFMPEG,
    "ffmpeg -i in.mkv -c:v ⌶ out.webm",
    "ff-codecs.codec where stream=v, ext=webm"
)]
#[case::which_signature(PS, "ps -⌶", "reading 1 of 2")]
fn the_shell_says_what_it_read(#[case] spec: &str, #[case] line: &str, #[case] said: &str) {
    let (line, cursor) = super::shell::marked(line);
    let why = shell(spec).eval(&format!(
        "debug complete r#'{line}'# --cursor {cursor} | get declared.sections | to nuon"
    ));
    assert!(why.contains(said), "{why}");
}

/// Inside a structured value, what is typed is read from its start: `nightly-` goes on with the
/// word, and is no `nightly` with a space forgotten after it.
#[test]
fn a_structured_value_goes_on_with_what_is_typed_of_it() {
    let shell = shell(
        r#"type chan = string@[stable nightly] | ["nightly-" year: int]
           extern t [--c: chan]"#,
    );
    shell
        .at("t --c nightly-⌶")
        .excludes(&["nightly -", "nightly"]);
}
