use super::*;

#[test]
fn strict_calls_are_routed_and_read_as_completion_reads_them() {
    // Options before a subcommand are the options of the command they follow, and `@global` ones
    // count toward the subcommand's rules.
    strict(
        "@global [--repository --profile]
         extern --strict jj [--repository(-R): string, --profile: string, --no-pager]
         @at-most-one [--profile --at-op]
         extern --strict \"jj log\" [-r*: string, --limit(-n): int, --at-op: string, --instances: ...string]", &[("jj -R repo log -r @", 0), ("jj -R repo --no-pager log -n 3", 0), ("jj -R repo log --bogus", 1), ("jj -R repo log -n many", 1), ("jj --profile p log --at-op o", 1), ("jj log --instances a b", 0), ("jj log --instances", 1)]);

    // A value is checked by the grammar that completes it.
    strict(
        "const FMT = {pdf: \"PDF document\", svg: \"SVG graphic\"}
         type port-vis = [port: int \":\" visibility: string@[public private org]]
         extern --strict render [--format: string@$FMT, ...ports: port-vis]",
        &[
            ("render --format pdf 8080:public 3000:org", 0),
            ("render --format docx", 1),
            ("render 8080:bogus", 1),
            ("render http:public", 1),
        ],
    );

    // A root reading's required group is its own, not its subcommands'.
    strict(
        "@global
         extern --strict tool [--account: string]
         extern --strict tool [(--help(-h) | --version(-v))]
         extern --strict \"tool sub\" []",
        &[
            ("tool sub", 0),
            ("tool --account a sub", 0),
            ("tool --version", 0),
        ],
    );
}

#[test]
fn an_optional_value_is_the_next_word_unless_it_is_an_option() {
    let declarations = "extern --strict \"cargo build\" [--bin?: string@[demo tool], --release]";
    strict(
        declarations,
        &[
            ("cargo build --bin", 0),
            ("cargo build --bin --release", 0),
            ("cargo build --bin demo --release", 0),
            ("cargo build --bin=tool", 0),
            ("cargo build --bin nope", 1),
        ],
    );

    let shelf = Shelf::of(declarations);
    shelf.offers(&[
        ("cargo build --bin ⌶", "demo tool"),
        ("cargo build --bin -⌶", "--release"),
        ("cargo build --bin demo -⌶", "--release"),
    ]);
    rejected("extern_only_syntax", &["def f [--bin?: string] {}"]);
}

#[test]
fn options_first_leaves_the_words_after_the_first_positional_to_it() {
    let declarations = "@options-first
        extern --strict python3 [-c: string, -u, script?: path, ...args: string]";
    strict(
        declarations,
        &[
            ("python3 -u script.py --port 80", 0),
            ("python3 --port 80", 1),
        ],
    );
    Shelf::of(declarations).offers(&[("python3 -⌶", "-c -u"), ("python3 script.py -⌶", "")]);

    // It is the reading's: another reading of the command reads its options as before.
    let declarations = "extern --strict dmd [-O, ...files: path]
        @options-first
        extern --strict dmd [-O, -run, script: path, ...args: string]";
    strict(
        declarations,
        &[("dmd app.d -O", 0), ("dmd -run app.d --x", 0)],
    );
    Shelf::of(declarations).offers(&[("dmd app.d -⌶", "-O")]);
}

#[test]
fn a_word_is_read_wherever_its_parts_fit() {
    let shelf = Shelf::of(
        r#"def revs []: nothing -> table<value: string> { [] }
           type revset = [rev: string@revs.value ("-")* ("::")?]
           extern jj [-r: revset]"#,
    )
    .table("revs", "value", "main, sub-main");
    shelf.offers(&[("jj -r sub-m⌶", "sub-main"), ("jj -r sub-main::⌶", "")]);
    strict(
        r#"type warning = ["FS" code: int | name: string@[unused]]
           extern --strict fsc [--warn: warning]"#,
        &[
            ("fsc --warn FS0026", 0),
            ("fsc --warn unused", 0),
            ("fsc --warn FSx", 1),
        ],
    );
    // After a value whose end is known, a word begins where it is written.
    // `+MXas` is no flag, and `bf` then no positional `erl` takes.
    strict(
        r#"extern --strict erl ["+M<alloc: string@[E S]>as": string@[bf gf]]"#,
        &[("erl +MEas bf", 0), ("erl +MXas bf", 2)],
    );
    // Each glued flag that may read the word offers what it reads next.
    let shelf =
        Shelf::of(r#"extern erl ["+M<a: string@[E S]>as": string, "+M<b: string@[E S]>mmc": int]"#);
    shelf.offers(&[("erl +ME⌶", "as mmc")]);
}

#[test]
fn flags_named_by_a_provider_and_inherited_ones_complete_beside_the_others() {
    let shelf = Shelf::of(
        r#"def opts []: nothing -> table<value: string> { [] }
           extern "mask deploy" ["--<opt: string@opts.value>": string, --verbose]
           @global [--repository]
           extern jj [--repository(-R): string, --no-pager]
           extern "jj log" [-r: string]"#,
    )
    .table("opts", "value", "env, region");
    shelf.offers(&[
        ("mask deploy --⌶", "--verbose env region"),
        ("mask deploy --v⌶", "--verbose"),
        ("jj -R repo log -⌶", "-r"),
    ]);
}

#[test]
fn strict_calls_report_extra_positionals_unless_an_alias_may_expand_them() {
    strict(
        "extern --strict tool [file: string]
         def aliases []: nothing -> table<name: string, expansion: string> { [] }
         @expand aliases
         extern --strict vcs [--version]
         extern --strict \"vcs log\" [-n: int]",
        &[
            ("tool a", 0),
            ("tool a b", 1),
            ("vcs log -n 3", 0),
            ("vcs co -b x", 0),
        ],
    );
}

#[test]
fn a_structured_value_is_offered_from_where_it_is_typed() {
    let shelf = Shelf::of(
        r#"type pick = string@[a b] | ["x=" text]
           type chan = string@[stable nightly] | ["nightly-" year: int]
           extern t [
             --o: pick
             --d: [kind: string@[decimal_len string] ":" p: string]
             --c: chan
             --m: ["lim=" n: int ("k" | "m")?]
             --s: [("-")? key: string@[committerdate refname]]
             n: int | string@[foo bar]
           ]"#,
    );
    shelf.offers(&[
        ("t --o ⌶", "a b x="),
        ("t --d decimal_len:⌶", ""),
        ("t --c nightly-⌶", ""),
        ("t --m lim=1⌶", "k m"),
        ("t --s -comm⌶", "committerdate"),
        ("t ⌶", "bar foo"),
    ]);
    // A source goes on the type whose values it lists, not after a whole union.
    rejected(
        "invalid_sequence",
        &["extern bad [n: oneof<int, string>@[foo bar]]"],
    );
}

#[test]
fn a_double_dash_among_a_flag_s_words_ends_the_options() {
    let declarations = "extern --strict R [--vanilla, --args?: (--, ...args: string), file?: path]
        extern --strict tcsh [-f, -b: (--, script: path, ...args: string), script?: path]";
    strict(
        declarations,
        &[
            ("R --vanilla --args --foo bar -x", 0),
            ("R --args", 0),
            ("R --vanilla --bogus", 1),
            ("tcsh -f -b run.csh -v -x", 0),
            ("tcsh -b", 1),
        ],
    );
    let shelf = Shelf::of(declarations);
    shelf.offers(&[
        ("R --args --x -⌶", ""),
        ("tcsh -b run.csh -⌶", ""),
        ("R --va⌶", "--vanilla"),
    ]);
    rejected(
        "invalid_sequence",
        &["extern bad [--run: (main: string, --)]"],
    );
}

#[test]
fn spellings_read_as_the_program_reads_them() {
    strict(
        r#"extern --strict erl [+A: int, --p=: [i: int "=" c: text], --[no]color(-c --colour)]"#,
        &[
            ("erl +A10", 0),
            ("erl +Ax", 1),
            (r#"erl --p="5=red""#, 0),
            ("erl --nocolour --colour", 0),
        ],
    );
    // A table whose values ignore case joins a value written in any case.
    let shelf = Shelf::of(
        r#"const C = {options: {case_sensitive: false}, completions: {ACL: ""}}
           const T = {options: {case_sensitive: false}, completions: [[redis_cmd subcmd]; [ACL CAT] [GET x]]}
           extern t [redis_cmd?: string@$C, subcmd?: string@$T.subcmd]"#,
    );
    shelf.offers(&[("t acl ⌶", "CAT")]);
}

#[test]
fn a_choice_inside_a_choice_offers_each_of_its_alternatives() {
    let shelf =
        Shelf::of(r#"extern t [target: string, ("get" | "set" ("a" | "b" val: string | "c"))]"#);
    shelf.offers(&[("t x ⌶", "get set"), ("t x set ⌶", "a b c")]);
}

#[test]
fn a_constant_s_values_are_offered_as_they_are_written() {
    // A record whose `completions` describes a value is one of values, no completer's answer.
    let shelf = Shelf::of(
        r#"const K = {completions: "Shell completions", man: "Manpage"}
           const W = {all: "Every warning", none: "No warnings"}
           extern t [-W[=]: string@$W, k?: string@$K]"#,
    );
    shelf.offers(&[("t ⌶", "completions man")]);
    // A flag's attached forms offer a constant's values, as a list's.
    shelf.offers(&[("t -W⌶", "-W -Wall -Wnone")]);
    rejected("invalid_sequence", &["extern bad [--long (-s --alt)]"]);
}

#[test]
fn a_flag_may_take_the_rest_of_the_call_as_a_command_line() {
    let declarations = "extern --strict t [-c: ...string@command, -v, file?: string]";
    strict(
        declarations,
        &[
            ("t -c git status", 0),
            ("t -v -c rm -rf x", 0),
            ("t --help -v", 0),
            ("t -c", 1),
        ],
    );
    let shelf = Shelf::of(declarations);
    assert_eq!(shelf.command_starts("t -v -c git ch⌶"), Some(3));
    // The command line is a call of the command it names, checked when that one is strict.
    strict(
        "extern --strict t [-c: ...string@command]
         extern --strict sudo [...command: string@command]
         extern --strict git [--quiet]",
        &[
            ("t -c git --quiet", 0),
            ("t -c git --bogus", 1),
            ("sudo git --bogus", 1),
        ],
    );

    // A `--` where a command line begins is no part of it, after the options have ended too.
    let shelf = Shelf::of("@options-first\nextern mosh [host: string, ...cmd: string@command]");
    assert_eq!(shelf.command_starts("mosh host -- to⌶"), Some(3));
}

#[test]
fn numbers_and_versions_are_offered_in_their_order() {
    let shelf = Shelf::of(
        "const versions = [[v]; [1.0.0-rc.10] [0.10.0] [1.0.0] [1.0.0-rc.2]]
         def jobs []: nothing -> table<value: string> { [] }
         extern make [-j: string@jobs.value, -v: string@$versions.v, -u: string@users, -s: string@signals]",
    )
    .table("jobs", "value", "1, 10, 11, 2")
    .system(BuiltinTable::Users, &["bob", "al"])
    .system(BuiltinTable::Signals, &["TERM", "HUP"]);
    for (line, expected) in [
        ("make -j ⌶", "1 2 10 11"),
        ("make -v ⌶", "0.10.0 1.0.0-rc.2 1.0.0-rc.10 1.0.0"),
        ("make -u ⌶", "bob al"),
        ("make -s ⌶", "TERM HUP"),
    ] {
        let section = &shelf.answer(line).sections[0];
        let values: Vec<&str> = section.offers.iter().map(|o| o.value.as_str()).collect();
        assert_eq!(
            section.order,
            nu_completion::Order::RankedThenGiven,
            "{line}"
        );
        assert_eq!(values.join(" "), expected, "{line}");
    }
}

#[test]
fn a_negative_number_is_a_value_unless_the_command_spells_a_flag_so() {
    strict(
        "extern --strict ssh [(-4 | -6)?, -v, host: string, ...command: string]
         extern --strict calc [-e: string, n: number]",
        &[
            ("ssh -4 web uptime", 0),
            ("ssh -4 -6 web", 1),
            ("ssh web tail -10", 0),
            ("calc -1e5", 0),
        ],
    );
}

#[test]
fn a_group_of_one_asks_for_what_it_writes() {
    let declarations = "extern --strict chown [--from: string, (--reference: path), ...files: path]
        extern --strict chown [--from: string, owner: string, ...files: path]";
    strict(
        declarations,
        &[
            ("chown --reference a.txt f", 0),
            ("chown root f", 0),
            ("chown", 1),
        ],
    );
    Shelf::of(declarations).offers(&[("chown --from a -⌶", "--reference")]);
}

#[test]
fn a_flag_may_require_a_positional() {
    strict(
        "@requires [--edit-page] [command]
         extern --strict tldr [command?: string, --edit-page, --update]
         @requires [--x] [a]
         @requires [--x] [b]
         @requires [--y] [a b]
         extern --strict t [--x, --y, a?: string, b?: string]
         type more = (c?: string)
         @requires [--z] [c]
         extern --strict s [--z, ...more]",
        &[
            ("tldr --edit-page tar", 0),
            ("tldr --edit-page", 1),
            ("tldr --update", 0),
            ("tldr tar", 0),
            // Two requirements of one flag are two.
            ("t --x one two", 0),
            ("t --x one", 1),
            ("t one", 0),
            // One of those a requirement names is enough.
            ("t --y one", 0),
            ("t --y", 1),
            // A positional that a spread gives is one.
            ("s --z here", 0),
            ("s --z", 1),
        ],
    );
    rejected(
        "No flag `cmd` in this extern",
        &["@requires [--edit-page] [cmd]\nextern tldr [command?: string, --edit-page]"],
    );
}

#[test]
fn a_word_written_in_named_parts_joins_as_one_written_whole() {
    let shelf = Shelf::of(
        r#"def windows []: nothing -> table<session: string, window: string> { [] }
           def sessions []: nothing -> table<session: string> { [] }
           type session = [session: string@sessions.session]
           type target = [session ":" window: string@windows.window]
           extern tm [-t: target]"#,
    )
    .table("sessions", "session", "main, work")
    .table(
        "windows",
        "session window",
        "main editor, main logs, work build",
    );
    shelf.offers(&[("tm -t work:⌶", "build"), ("tm -t ⌶", "main work")]);
}

#[test]
fn a_list_offers_the_values_its_items_have_not_given() {
    let shelf = Shelf::of("extern ip [--state: list<string@[new established related]>]");
    shelf.offers(&[
        ("ip --state new,⌶", "established related"),
        ("ip --state new,related,⌶", "established"),
    ]);
}

#[test]
fn a_section_may_open_inside_another() {
    let declarations = r#"extern pac [--query(-Q), --sync(-S)]
        extern "pac -Q" [--owns(-o): path, --info(-i)]
        extern "pac -Q -o" [--quiet(-q)]"#;
    Shelf::of(declarations).offers(&[
        ("pac -Q -o x --⌶", "--info --quiet --sync"),
        ("pac -Q --⌶", "--info --owns --sync"),
    ]);
}

#[test]
fn a_group_of_one_negatable_flag_asks_for_either_spelling() {
    strict(
        "extern --strict p [(--[no-]delete(-d))]",
        &[("p --delete", 0), ("p --no-delete", 0), ("p", 1)],
    );
}

#[test]
fn a_word_no_value_of_its_set_does_not_derail_what_follows() {
    let shelf = Shelf::of(
        r#"const C = {a: "x"}
           extern f [(-perm: [m: string@$C] | -name: string)*]"#,
    );
    shelf.offers(&[("f -perm b -⌶", "-name -perm")]);
    strict(
        r#"const C = {a: "x"}
           extern --strict p [-e: string@$C]"#,
        &[("p -e a", 0), ("p -e b", 1)],
    );
}

#[test]
fn a_provider_s_value_inside_a_word_is_matched_from_its_start() {
    let shelf = Shelf::of(
        r#"def nets []: nothing -> table<name: string> { [] }
           type net = string@nets.name | [net: string@nets.name ":" o: string]
           extern dk [--n: net]"#,
    )
    .table("nets", "name", "backend, frontend");
    shelf.offers(&[("dk --n back⌶", "backend"), ("dk --n backend:⌶", "")]);
}

#[test]
fn a_parameter_of_an_extern_may_be_of_either_of_two_types() {
    let declarations = r#"const FORMATS = {json: "JSON", yaml: "YAML"}
        extern --strict conv [--format: string@$FORMATS | string, --sort: ["asc"] | ["desc"], file?: path]"#;
    strict(
        declarations,
        &[
            ("conv --format json", 0),
            ("conv --format toml", 0),
            ("conv --sort desc a.txt", 0),
            ("conv --sort up", 1),
        ],
    );
    Shelf::of(declarations).offers(&[
        ("conv --format ⌶", "json yaml"),
        ("conv --sort ⌶", "asc desc"),
    ]);
}

#[test]
fn a_type_may_be_either_of_two_wherever_a_type_is_written() {
    let declarations = r#"const LEVELS = {warn: "Warnings", info: "Information"}
        type shared = (--first, --format: string@$LEVELS | string, --second)
        extern --strict log [(--quiet | --level: string@$LEVELS | string)?, ...shared]
        extern --strict mpv [--vo=: string@[gpu x11] | string, --tags: list<string@[a b] | string>]"#;
    strict(
        declarations,
        &[
            ("log --first --second", 0),
            ("log --level custom --format other", 0),
            ("log --quiet --level warn", 1),
            ("mpv --vo=gpu --tags a,zzz", 0),
            ("mpv --vo=custom", 0),
        ],
    );
    Shelf::of(declarations).offers(&[
        ("log --level ⌶", "info warn"),
        ("log --format ⌶", "info warn"),
        ("mpv --vo=⌶", "gpu x11"),
        ("mpv --tags a,⌶", "b"),
    ]);
}

#[test]
fn a_reading_whose_list_a_word_is_no_value_of_is_dropped() {
    let shelf = Shelf::of(
        "extern t [option: string@[a b], value?: string@[x]]
         extern t [option: string@[c d], value?: string@[y]]",
    );
    shelf.offers(&[("t a ⌶", "x"), ("t c ⌶", "y")]);
}

#[test]
fn strict_reads_a_grammar_of_words_as_completion_does() {
    strict(
        "type expr = ((-type: string@[f d] | -name: string)*)
         extern --strict fd3 [...e: expr]
         extern --strict jqx [--arg*: (name: string, value: int)]",
        &[
            ("fd3 -type f -name x", 0),
            ("fd3 -type q", 1),
            ("def f [x] { fd3 -type f -name $x }", 0),
            ("def f [x] { fd3 -type q -name $x }", 1),
            ("jqx --arg a 1", 0),
            ("jqx --arg a b", 1),
        ],
    );
}

#[test]
fn a_value_spelled_like_an_option_is_its_positional() {
    let declarations = r#"extern --strict nc2 [listen: string@["--listen=-"], port: int@[8080]]"#;
    let shelf = Shelf::of(declarations);
    shelf.offers(&[("nc2 --listen=- ⌶", "8080")]);
    strict(
        declarations,
        &[("nc2 --listen=- 8080", 0), ("nc2 --listen=- 8080 2", 1)],
    );
    // It is no short flag with a value glued to it either.
    strict(
        r#"@options-first
           extern --strict lfe [-e*: string, term: string@["-extra"], ...args: string]"#,
        &[("lfe -extra --raw 1", 0), ("lfe -e x -extra --raw", 0)],
    );
}

#[test]
fn a_bare_global_marks_the_flags_of_its_own_reading() {
    let shelf = Shelf::of(
        r#"extern gc [--version]
           @global
           extern gc [--verbose]
           extern "gc sub" [--x]"#,
    );
    shelf.offers(&[("gc sub --⌶", "--verbose --x")]);
}

#[test]
fn a_command_attached_to_its_flag_completes_as_a_command_name() {
    let shelf = Shelf::of("extern fp [--command: string@command, app: string@[org.app]]");
    assert_eq!(shelf.command_starts("fp --command=bas⌶"), Some(1));
    shelf.offers(&[("fp --command=bash ⌶", "org.app")]);
    // A command's name in the next word is that word alone; what follows is the call's.
    assert_eq!(shelf.command_starts("fp --command bas⌶"), Some(2));
    shelf.offers(&[("fp --command bash ⌶", "org.app")]);
    strict(
        "extern --strict bat [--pager: string@command, file?: path]",
        &[
            ("bat --pager less file.rs", 0),
            ("bat --pager less file.rs extra", 1),
        ],
    );
}

#[test]
fn a_flag_may_leave_out_its_values_or_its_last_words() {
    let declarations = "extern --strict tp [
            --out?: ...string@[Html Lcov], --bin: string@[a b],
            --callers-of: (pattern: string, depth?: int), file?: path
        ]";
    strict(
        declarations,
        &[
            ("tp --out", 0),
            ("tp --out Html Lcov --bin a", 0),
            ("tp --out --bin a", 0),
            ("tp --callers-of x", 0),
            ("tp --callers-of x 3", 0),
            ("tp --callers-of x --bin a", 0),
            ("tp --callers-of", 1),
        ],
    );
    Shelf::of(declarations).offers(&[
        ("tp --out ⌶", "Html Lcov"),
        ("tp --out Html --bin ⌶", "a b"),
    ]);

    // A flag's words may end in a rest, as a script's arguments after it do.
    let declarations = "extern --strict pwsh [-File: (script: path, ...args: string), -NoLogo]";
    strict(
        declarations,
        &[
            ("pwsh -NoLogo -File a.ps1 x y", 0),
            ("pwsh -File a.ps1", 0),
            ("pwsh -File", 1),
        ],
    );
}

#[test]
fn a_global_flag_before_a_subcommand_opens_its_section() {
    let shelf = Shelf::of(
        r#"@global [-Z]
           extern sc [-Z: string@[unstable-options]]
           extern "sc check" [--x]
           extern "sc check -Z unstable-options" [--witness-hints]"#,
    );
    shelf.offers(&[
        ("sc check --⌶", "--x"),
        ("sc check -Z unstable-options --⌶", "--witness-hints --x"),
        ("sc -Z unstable-options check --⌶", "--witness-hints --x"),
    ]);
}

#[test]
fn strict_reports_a_word_that_names_no_subcommand() {
    // The words after an unknown subcommand are its own; `lone` names no positional, so it takes
    // none.
    strict(
        r#"extern --strict pa [--v]
           extern --strict "pa diff" [first?: string]
           extern --strict lone [--v]"#,
        &[
            ("pa diff a", 0),
            ("pa unexpected more words", 1),
            ("pa diff a b", 1),
            ("lone any words", 2),
        ],
    );
}

#[test]
fn strict_checks_the_words_a_rest_hands_to_another_extern() {
    strict(
        "extern --strict cg [--release, --bin: string@[app]]
         extern --strict zig [--zig-only, ...args: string@(argv-of cg)]",
        &[
            ("zig --zig-only --release --bin app", 0),
            ("zig --release --bin nope", 1),
        ],
    );
}

#[test]
fn strict_reads_a_glued_value_as_its_flag_spelling() {
    strict(
        "extern --strict cc2 [-O<level>: string@[0 1 2 3 s fast], -I<dir>: path, ...files: path]",
        &[
            ("cc2 -O2 -Iinc a.c", 0),
            ("cc2 -O9 a.c", 1),
            ("cc2 -Ofast", 0),
        ],
    );
}

#[test]
fn strict_reads_a_quoted_attached_value_as_the_program_gets_it() {
    strict(
        r#"extern --strict tf [-var*: [k: string@[env region] "=" v: text], --target: string@[a b]]"#,
        &[
            (r#"tf -var="env=prod" --target="a""#, 0),
            (r#"tf -var="zone=1""#, 1),
            ("tf --target='c'", 1),
        ],
    );
}

#[test]
fn a_section_names_a_glued_flag_without_its_equals_sign() {
    let shelf = Shelf::of(
        r#"extern gcc2 [-std=: string@[c11 c17], --y]
           extern "gcc2 -std=c17" [--c17-only]"#,
    );
    shelf.offers(&[
        ("gcc2 -std=c17 --⌶", "--c17-only --y"),
        ("gcc2 -std=c11 --⌶", "--y"),
    ]);
}

#[test]
fn a_word_that_begins_as_a_negative_number_is_a_value() {
    strict(
        r#"type slice = [("+" | "-")? start: int (":" (("-")? end: int)?)?]
           extern --strict choose [-f: string, ...choices: slice]"#,
        &[("choose -3:-1", 0), ("choose -1 0:2", 0), ("choose -x", 1)],
    );
}

#[test]
fn options_first_offers_no_options_once_its_positional_is_given() {
    let shelf = Shelf::of(
        "@options-first
         extern gron [--ungron, --stream, target?: path]",
    );
    shelf.offers(&[("gron --⌶", "--stream --ungron"), ("gron data.json -⌶", "")]);
}

#[test]
fn a_flag_may_have_other_spellings() {
    let declarations = "extern --strict lz [
            --screen-mode(-sm): string@[half full], --limit(-l --lim): int,
            --fixed-strings(-F -s --string-mode), --verbose(-v)
        ]";
    // Every spelling is the one flag: given twice, it's repeated.
    strict(
        declarations,
        &[
            ("lz -sm half --lim 3", 0),
            ("lz -s -v", 0),
            ("lz --string-mode", 0),
            ("lz -vF", 0),
            ("lz -sm quarter", 1),
            ("lz --strings", 1),
            ("lz -s --fixed-strings", 1),
        ],
    );
    Shelf::of(declarations).offers(&[
        ("lz -sm ⌶", "full half"),
        ("lz --string⌶", "--string-mode"),
        ("lz --fix⌶", "--fixed-strings"),
    ]);
}

#[test]
fn a_literal_that_is_no_word_is_read_wherever_it_is_written() {
    strict(
        r#"const BASES = {size: "Size", name: "Name"}
           extern --strict sq [
               --embed*: ["0x" hex: string | id: int], --within: [("P" | "p") body: text],
               -s: [f: string@$BASES ("_")?], --host*: [("host" ":")? name: string]
           ]"#,
        &[
            ("sq --embed 0xa0000d --embed 10", 0),
            ("sq --within PT10H", 0),
            ("sq -s size_", 0),
            ("sq --host host:a --host hostname", 0),
        ],
    );
}

#[test]
fn a_type_may_list_an_externs_parameters_for_a_spread() {
    let declarations = r#"type cliff-args = (--unreleased(-u), ...range: string@[v1..v2 v2..v3])
        extern --strict "gitc cliff" [...cliff-args]
        extern --strict gitc-cliff [...cliff-args]"#;
    strict(
        declarations,
        &[
            ("gitc cliff -u v1..v2 v2..v3", 0),
            ("gitc-cliff -u bogus", 1),
        ],
    );
    Shelf::of(declarations).offers(&[("gitc-cliff ⌶", "v1..v2 v2..v3")]);
    rejected(
        "invalid_sequence",
        &["type args = (--x, ...rest: string)
         extern bad [--r: args]"],
    );
}

#[test]
fn a_strict_declaration_takes_only_the_positionals_it_names() {
    const EXTRA: Option<&str> = Some("Extra positional argument.");
    const MISSING: Option<&str> = Some("Missing required positional argument.");
    strict_says(
        r#"extern --strict ruff [(--all | rule: string)]
        extern --strict "shards install" [--frozen]
        extern --strict cococo [--x, ...args: any]
        extern --strict fresh [--safe, ...files: path]
        extern --strict fresh [(--cmd: string@[config grammar])]
        extern --strict "fresh --cmd config" [action: string@[show paths]]"#,
        &[
            ("ruff --all E501", EXTRA),
            ("ruff E501", None),
            ("shards install --frozen extra", EXTRA),
            ("shards install --frozen", None),
            ("cococo --x anything -- --y", None),
            ("fresh --cmd config", MISSING),
        ],
    );
}

#[test]
fn a_quoted_spelling_among_parameters_is_a_flag() {
    let declarations = r#"extern --strict bazel ["--graph:factored", "--<sw: string@[no-tests with-x]>", target?: string]"#;
    strict(
        declarations,
        &[
            ("bazel --graph:factored //app", 0),
            ("bazel --no-tests //app", 0),
            ("bazel --other", 1),
        ],
    );
    Shelf::of(declarations).offers(&[("bazel --g⌶", "--graph:factored")]);
}

#[test]
fn a_constant_that_answers_as_a_completer_says_how_its_values_match() {
    let declarations = r#"const LEVELS = {
            options: {case_sensitive: false}
            completions: {INFO: "Information", DEBUG: "Everything"}
        }
        const MODES = [fast safe]
        extern --strict log [--level: string@$LEVELS, --mode: string@$MODES]"#;
    strict(
        declarations,
        &[
            ("log --level info", 0),
            ("log --level Debug", 0),
            ("log --level trace", 1),
            ("log --mode FAST", 1),
        ],
    );
    Shelf::of(declarations).offers(&[("log --level ⌶", "DEBUG INFO")]);

    // Inside a word, the values are read as words in any case, so they end the text before them.
    let declarations = r#"const HEX = {options: {case_sensitive: false}, completions: {"0x": ""}}
        const UNITS = {options: {case_sensitive: false}, completions: {Gi: "", KiB: "", Ki: ""}}
        extern --strict hx [
            --skip: [p: string@$HEX n: text] | [(n: int | f: float) u: string@$UNITS]
        ]"#;
    strict(
        declarations,
        &[
            ("hx --skip 0X1f", 0),
            ("hx --skip 10gi", 0),
            ("hx --skip 1.5Gi", 0),
            ("hx --skip 10", 1),
        ],
    );
    Shelf::of(declarations).offers(&[("hx --skip 4k⌶", "Ki KiB"), ("hx --skip 10G⌶", "Gi")]);
}

#[test]
fn a_spelling_that_ends_in_an_equals_sign_takes_its_value_attached() {
    let declarations = r#"extern --strict swipl [
        --on-error(--on_error)=: string@[print halt], "--mm:": string@[orc arc], file?: path
    ]"#;
    strict(
        declarations,
        &[
            ("swipl --on-error=halt", 0),
            ("swipl --on_error=halt", 0),
            ("swipl --mm:orc a.pl", 0),
            ("swipl --on-error=bogus", 1),
            ("swipl --on-error halt", 1),
        ],
    );
    let shelf = Shelf::of(declarations);
    shelf.offers(&[
        ("swipl --on_error=⌶", "halt print"),
        ("swipl --mm:⌶", "arc orc"),
    ]);
    rejected("invalid_sequence", &["extern bad [--seed=<n>: int]"]);
    // A hole that names the flag comes before the `=`.
    strict(
        r#"extern --strict premake ["--<opt: string@[os cc]>="*: string@[linux gcc]]"#,
        &[
            ("premake --os=linux --cc=gcc", 0),
            ("premake --os=bsd", 1),
            ("premake --os linux", 2),
        ],
    );
}

#[test]
fn a_default_value_reads_as_in_a_signature() {
    strict(
        "extern --strict tool [--jobs = 4, target = main]
        const props = {lightness: \"CIE L*\", hue: \"hue\"}
        extern --strict \"pastel set\" [property: string@$props, value: number]",
        &[
            ("tool --jobs 8", 0),
            ("tool", 0),
            ("pastel set hue 0.5", 0),
            ("pastel set bogus 1", 1),
        ],
    );
}

#[test]
fn a_provider_named_without_a_column_keeps_its_rows() {
    let shelf = Shelf::of(
        "@refresh 5min
        def bins [] { [[value]; [a] [b]] }
        def targets []: nothing -> table<name: string> { [] }
        extern t [--bin: string@bins, target?: string@targets]",
    )
    .table("bins", "value", "app, cli")
    .table("targets", "name", "x86, arm");
    shelf.offers(&[("t --bin ⌶", "app cli"), ("t ⌶", "arm x86")]);
}

#[test]
fn a_positional_after_a_rest_takes_the_last_words() {
    let declarations =
        "extern --strict ouch [(...inputs: path)+, output: string@[out.zip out.tar.gz], -v]";
    strict(
        declarations,
        &[
            ("ouch a.txt b.txt out.zip", 0),
            ("ouch a.txt -v out.zip", 0),
            ("ouch out.zip", 1),
            ("ouch a.txt b.txt c.txt", 1),
        ],
    );
    Shelf::of(declarations).offers(&[("ouch a.txt b.txt o⌶", "out.tar.gz out.zip")]);
}

#[test]
fn an_alternative_that_claims_a_word_and_fails_leaves_it_to_the_others() {
    strict(
        r#"type target = ["//" package: string ":" name: string] | string
        const UNITS = {options: {case_sensitive: false}, completions: {KiB: "", MiB: ""}}
        extern --strict bz [target: target, --size: [n: int unit: string@$UNITS]]"#,
        &[
            ("bz //app:main", 0),
            ("bz //x", 0),
            ("bz x --size 4kib", 0),
            ("bz x --size 4kb", 1),
        ],
    );
}

#[test]
fn text_reads_on_to_where_the_rest_of_the_word_reads() {
    let declarations = r#"const K = {options: {case_sensitive: false}, completions: {limit: ""}}
        extern --strict q [
            query: [text (" " string@$K.value(value: limit) " " n: int)?]
            --to: [host: string (":" port: int)?]
        ]"#;
    // Text stops before ` limit`, which the `limit` part then doesn't read.
    strict(
        declarations,
        &[
            ("q 'size > 1 LIMIT 5'", 0),
            ("q 'size > 1'", 0),
            ("q 'size limit x'", 1),
            ("q x --to web:22", 0),
            ("q x --to web:http", 1),
        ],
    );
    Shelf::of(declarations).offers(&[("q 'size > 1 li⌶", "limit")]);
}

#[test]
fn each_place_a_type_is_written_joins_on_its_own() {
    let shelf = Shelf::of(
        r#"const KV = [[param value]; [tls "true"] [tls "false"] [journal "yes"]]
        type kv = [param: string@$KV.param "=" value: string@$KV.value]
        extern mg [uri: ["mongodb://" host: string "/?" kv ("&" kv)*]]"#,
    );
    shelf.offers(&[
        ("mg mongodb://h/?tls=⌶", "false true"),
        ("mg mongodb://h/?tls=true&journal=⌶", "yes"),
        ("mg mongodb://h/?tls=true&⌶", "journal tls"),
    ]);
}

#[test]
fn a_flag_may_be_negated_by_any_prefix() {
    let declarations = "extern --strict bazel [--[no]home_rc, --[no-]color]";
    strict(
        declarations,
        &[
            ("bazel --nohome_rc --no-color", 0),
            ("bazel --no-home_rc", 1),
        ],
    );
    Shelf::of(declarations).offers(&[("bazel --no⌶", "--no-color --nohome_rc")]);
}

#[test]
fn a_group_of_one_in_a_spread_type_is_required() {
    strict(
        "type target = ((--target: string))
        extern --strict build [...target, --verbose]",
        &[("build --verbose", 1), ("build --target x", 0)],
    );
}

#[test]
fn an_unknown_option_is_reported_as_written() {
    strict_says(
        "extern --strict find [-name: string, -print, -x]
         extern --strict erlc [+warn_all, ...files: path]",
        &[
            (
                "find -nope",
                Some("The `find` command doesn't have flag `-nope`."),
            ),
            (
                "find -xq",
                Some("The `find` command doesn't have flag `-q`."),
            ),
            (
                "erlc +bogus a.erl",
                Some("The `erlc` command doesn't have flag `+bogus`."),
            ),
            ("erlc +5 a.erl", None),
        ],
    );
}

#[test]
fn a_call_that_opens_a_strict_section_is_checked() {
    strict(
        r#"extern lnav [-m, file?: path]
        extern --strict "lnav -m instances list" [--all]"#,
        &[
            ("lnav -m instances list --zzz", 1),
            ("lnav -m instances list --all", 0),
        ],
    );
}

#[test]
fn a_rest_repeated_once_or_more_needs_a_word() {
    strict(
        "extern --strict rargs [-e, (...cmd: string@command)+]
         extern --strict grex [(...inputs: string)+]",
        &[
            ("rargs -e", 1),
            ("rargs -e jq -r .foo", 0),
            ("grex", 1),
            ("grex a b", 0),
        ],
    );
}

/// A word's parts never list parameters, whether its type does so itself, through a choice, or
/// through a type declared further on; a recursive grammar of words names its holes instead.
#[test]
fn a_word_reaches_no_parameters_through_a_choice_or_a_later_type() {
    rejected(
        "invalid_sequence",
        &[
            "type opt = (-x | -y: int)
         type term = [\"!\" opt] | opt
         type expr = [term (\",\" term)*]",
            "type expr = [term (\",\" term)*]
         type term = [\"!\"] | opt
         type opt = (-x | -y: int)",
        ],
    );
    let shelf = Shelf::of(
        "type expr = (term: term ((-o | -a)? term: term)*)
         type term = (\"!\" term: term | \"(\" expr: expr \")\" | -x | -name: glob)
         extern --strict search [...expr: expr]",
    );
    shelf.offers(&[
        ("search -x -⌶", "-a -name -o -x"),
        ("search '(' -x ⌶", "! ( ) -a -name -o -x"),
    ]);
}

/// A literal is offered with the description written on it, as a flag is.
#[test]
fn a_literal_is_offered_with_its_description() {
    let shelf = Shelf::of(
        "extern --strict calc [a: int (
            \"x\"  # Multiply
            | \"/\"  # Divide
        ) b: int]",
    );
    for (value, description) in [("x", "Multiply"), ("/", "Divide")] {
        let offer = shelf.offer("calc 2 ⌶", value);
        assert_eq!(offer.description.as_deref(), Some(description));
    }
}

/// Where a command's flags have names (`-csv`), a word with one dash is one flag: `-stats` is no
/// `-s` with `tats` glued to it. Letters still cluster where no flag has a name.
#[test]
fn a_command_that_names_its_flags_does_not_cluster_them() {
    strict_says(
        "extern --strict duck [-csv, -s: string, -c: string]
         extern --strict tarr [-c, -v, -f: path]",
        &[
            (
                "duck -stats",
                Some("The `duck` command doesn't have flag `-stats`."),
            ),
            ("duck -s x -csv", None),
            ("tarr -cvf a.tar", None),
            ("tarr -cvfa.tar", None),
        ],
    );
}

/// Text reads on past a literal that what follows it there doesn't follow, though the literal is
/// written again elsewhere before what does: ` depth` of `a depth` is text, as only `by` follows
/// the space after it.
#[test]
fn text_reads_on_by_what_follows_a_literal_where_it_is_written() {
    strict(
        r#"extern --strict t [query: [r: text (" " string@[by] " " g: string@[size] (" " h: string@[depth])*)?]]"#,
        &[
            ("t 'a depth'", 0),
            ("t 'a by size depth'", 0),
            ("t 'a by size'", 0),
        ],
    );
}

#[test]
fn an_argument_joins_the_ones_already_typed() {
    Shelf::of(
        "const kinds = [[name ns]; [pod a] [svc b]]
         def jq-keys [file?: path] { [] }
         def items [--host(-H): string] { [] }
         type filter = [(' ')* '.' key: string@jq-keys]
         extern jq [(--from-file(-f): path | filter: filter), file?: path]
         extern k [--ns: string, kind: string@$kinds.name, name: string@[x y]]
         extern k [--ns: string, file: path, mode: string@[r w]]
         extern cli [--human(-H), item: string@items.item]",
    )
    .table("jq-keys file=data.json", "key", "name, version")
    .table("items", "item", "local")
    .table("items host=true", "item", "wrong")
    .offers(&[
        ("jq .⌶ data.json", "name version"),
        ("k --ns a pod ⌶", "r w x y"),
        ("k --ns b pod ⌶", "r w"),
        ("cli -H ⌶", "local"),
    ]);
}

#[test]
fn a_directory_flag_moves_what_follows_it() {
    let shelf = Shelf::of(
        r#"def files [] { [] }
           extern t [-C: directory@cwd, f: string@files.name, mode: string@[r w]]
           extern t [-C: directory@cwd, x: path, y: string@[p q]]
           extern t2 ["-C<dir>": directory@cwd, -X: directory@cwd, f: string@files.name, m: string@[r]]
           extern t2 ["-C<dir>": directory@cwd, -X: directory@cwd, x: path, y: string@[p]]
           extern envc [-C: directory@cwd, ...c: string@command]"#,
    )
    .kept("files", Some("/d"), "name", "here")
    .kept("files", None, "name", "home");
    shelf.offers(&[
        ("t -C /d here ⌶", "p q r w"),
        ("t -C /d home ⌶", "p q"),
        ("t2 -C/d here ⌶", "p r"),
        ("t2 -C/d home ⌶", "p"),
        ("envc -C /d t here ⌶", "p q r w"),
        ("envc -C /d t home ⌶", "p q"),
    ]);
}

#[test]
fn the_rest_of_a_line_is_a_command_line_of_its_own() {
    let shelf = Shelf::of(
        r#"type target = [(user: string "@")? host: string (":" port: int)?]
           extern ssh [destination: target, ...command: string@(remote destination)]
           extern git [sub?: string@[checkout commit]]
           extern find [...start: path, -exec: string@(command --until [";" "+"])]
           extern runner [-x: string@(command --until [";"] --placeholder "@@")]
           extern env [...e: [n: string@[HOME PATH] "=" text], -u: string@env, ...c: string@command]
           extern nice [--adjustment(-n): int, -<adjustment>: int, ...command: string@command]"#,
    );
    shelf.offers(&[
        ("ssh bob@staging:22 git ch⌶", "checkout"),
        ("ssh prod git ch⌶", "checkout"),
        ("env HOME=1 PATH=2 git ch⌶", "checkout"),
        ("runner -x echo ⌶", "@@"),
        ("runner -x echo @@ ⌶", "; @@"),
        ("find . -exec rm '{}' ⌶", "+ ; {}"),
        (r#"find . -exec rm "{}" ⌶"#, "+ ; {}"),
        ("find . -exec rm r#'{}'# ⌶", "+ ; {}"),
    ]);
    for (line, starts) in [
        ("find . -exec rm -r⌶", Some(3)),
        ("env HOME=1 PATH=2 cargo ch⌶", Some(3)),
        ("env HOME=⌶", None),
        ("nice -10 gi⌶", Some(2)),
    ] {
        assert_eq!(shelf.command_starts(line), starts, "{line}");
    }
}

#[test]
fn a_flag_opens_the_section_named_by_it() {
    let shelf = Shelf::of(
        r#"extern pm [(--sync(-S) | --query(-Q))]
           extern "pm -S" [--refresh(-y)*, --sysupgrade(-u)*, pkg?: string@[ripgrep fd]]
           extern "pm -Q" [--info(-i)]
           extern gitx [--bare, --help]
           extern "gitx --bare init" [--shared]
           def aliases [] { [] }
           extern pod [(--help | --version)]
           @expand aliases
           extern pod [--remote]
           extern "pod run" [--rm]"#,
    );
    let shelf = Shelf {
        aliases: HashMap::from([("ru", &["run"][..])]),
        ..shelf
    };
    shelf.offers(&[
        ("pm -Syu ⌶", "fd ripgrep"),
        ("pm -Sy⌶", "-Syu -Syy"),
        ("gitx ⌶", "--bare --help"),
        ("gitx --bare ⌶", "init"),
        ("gitx --bare init --⌶", "--shared"),
        ("pod ⌶", "ru run"),
        ("pod ru --⌶", "--rm"),
    ]);
}

/// Each value of a flag that may come again keeps its section open; a later value of one given
/// once, or that a `( … )*` group repeats, overrides the earlier.
#[test]
fn a_repeated_flag_keeps_each_section_it_opened() {
    for (flag, offered) in [
        ("--match(-m)*: string", "--comment --match --state"),
        ("--match(-m): string", "--comment"),
        ("(--match(-m): string)*", "--comment --match"),
    ] {
        Shelf::of(&format!(
            "extern iptables [{flag}]
             extern \"iptables -m state\" [--state: string]
             extern \"iptables -m comment\" [--comment: string]"
        ))
        .offers(&[("iptables -m state -m comment --⌶", offered)]);
    }
}

#[test]
fn each_reading_offers_what_may_come_next() {
    let shelf = Shelf::of(
        r#"def toolchains [] { [] }
           def refs [] { [] }
           module mps {
               export def p [] { [] }
               export extern main [-e, -u: list<string@p.u>]
               export extern main [b: [(string@[a u x])+]]
           }
           use mps
           extern "git diff" [--stat, ...revs: string@[main dev], --, ...paths: path]
           extern br [((--a --b) | --c)?, --d]
           @bundle
           extern tar [-x, -c, -b: int@[10 20], -f: path, ...files: path]
           extern kvcmd [-o: [text "." ext: string@[webm mp4]], -p: [text ":" port: string@[22 80]]]
           extern myssh [dest?: [(u: string "@")? h: string@toolchains (":" p: int)?]]
           extern "git switch" [branch?: string@[feature main], start?: string@[HEAD v1.0]]
           extern "git annotate" [(rev: string@[HEAD])?, kind: string@[blob]]"#,
    )
    .table("toolchains", "value", "stable, nightly");
    assert_eq!(shelf.readings("mps").len(), 2);
    assert_eq!(shelf.paths_in("git diff main -- ⌶"), Some(None));
    shelf.offers(&[
        ("mps au⌶", "a u x"),
        ("git diff main d⌶", "dev"),
        ("br --a --⌶", "--b --d"),
        ("tar xbf ⌶", "10 20"),
        ("kvcmd -o my.clip.⌶", "mp4 webm"),
        // Text runs to the last literal before a final part, `:` as `.` above.
        ("kvcmd -p a:b:⌶", "22 80"),
        ("myssh nobody⌶", ": @"),
        ("git switch ⌶", "feature main"),
        ("git switch main ⌶", "HEAD v1.0"),
        ("git annotate ⌶", "HEAD blob"),
    ]);
}

#[test]
fn a_command_of_many_choices_has_a_bounded_number_of_readings() {
    let choices = (0..8).map(|i| format!("(--f{i} | p{i}: string@[v{i}])"));
    let choices = choices.collect::<Vec<_>>().join(", ");
    let shelf = Shelf::of(&format!("extern many [{choices}]"));
    assert_eq!(shelf.readings("many").len(), 64);
}

#[test]
fn a_strict_call_is_checked_by_its_rules() {
    strict(
        "@requires [--cert] [--tls]
         @at-most-one [--json --yaml]
         extern --strict svc [
             --port(-p): int, --mode: string@[fast safe], --tls, --cert: path,
             --json, --yaml, target: string
         ]",
        &[
            ("svc -p 8080 --mode=fast --tls --cert a.pem --json api", 0),
            ("svc --help", 0),
            ("let rest = [api]; svc ...$rest", 0),
            ("svc api -p x", 1),
            ("svc api --mode slow", 1),
            ("svc api --bogus", 1),
            ("svc api --port", 1),
            ("svc api --json --yaml", 1),
            ("svc api --cert a.pem", 1),
            ("svc", 1),
        ],
    );
}

/// Types that are each empty or not, doubling at every level, make a grammar a chart reads at
/// once, whatever its depth: what it read is built from the parts that read something.
#[test]
fn a_grammar_of_empty_parts_that_double_is_read_at_once() {
    let doubling = (1..=35).map(|i| format!("type t{i} = [t{0} t{0}]\n", i - 1));
    let types = format!("type t0 = [(\"x\")?]\n{}", doubling.collect::<String>());
    let declarations = parse_ok(&format!("{types}extern --strict z [arg: [\"!\" t35]]"));
    let (checked, errors) = std::sync::mpsc::channel();
    std::thread::spawn(move || checked.send(reported(&declarations, "z '!'")));
    let errors = errors.recv_timeout(std::time::Duration::from_secs(30));
    assert_eq!(errors.expect("read in time"), Vec::<String>::new());
}

/// A call that runs command lines one after another is read one line after another, each as a
/// call of its own: thousands of them take no more stack than one, and the last is checked.
#[test]
fn command_lines_one_after_another_are_read_in_turn() {
    let line = format!("zz{} a --bogus", " a END".repeat(2000));
    let declarations = parse_ok(
        "extern --strict a [--x]
         extern --strict zz [...args: string@(command --until [END] --repeat)]",
    );
    let errors = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(move || reported(&declarations, &line))
        .expect("a thread")
        .join()
        .expect("no overflow");
    assert_eq!(errors.len(), 1, "{errors:?}");
}

/// A group whose alternatives are each many flags is one rule, which a call keeps by writing the
/// flags of one alternative.
#[test]
fn alternatives_of_many_flags_are_one_rule() {
    let flags = |p: &str| (0..200).map(|i| format!("--{p}{i}")).collect::<Vec<_>>();
    let declaration = format!(
        "extern --strict z [({} | {})]",
        flags("a").join(" "),
        flags("b").join(" ")
    );
    assert_eq!(Shelf::of(&declaration).readings("z")[0].rules.len(), 1);
    strict(
        &declaration,
        &[("z --a0 --a199", 0), ("z --b7 --b8", 0), ("z --a0 --b0", 1)],
    );
}

/// A value too long to read, or read once the call has spent what it may, is the program's to
/// check, and so is a call that no form read fits where a declaration has more of them: here two
/// for each of seven positionals.
#[test]
fn a_call_too_big_to_read_is_left_to_the_program() {
    let long = format!("t {}", "x".repeat(4097));
    let wide = format!("t {}", "é".repeat(2049));
    let spent = format!("t{} bogus", " --p 1:a".repeat(5000));
    let choices =
        |alternative: fn(usize) -> String| Vec::from_iter((1..=7).map(alternative)).join(" ");
    let ints = choices(|i| format!("(a{i}: int | b{i}: int)"));
    strict(
        &format!(
            r#"type port = [n: int ":" v: string@[a b]]
               extern --strict t [--p*: port, x?: ["ok"]]
               extern --strict ints [{ints}]
               extern --strict words [{}]
               extern --strict last [{ints} (--x | y: int)]
               extern --strict first [(y: int | --x) {ints}]"#,
            choices(|_| r#"("a" | "b")"#.to_owned()),
        ),
        &[
            ("t ok", 0),
            ("t bogus", 1),
            (&long, 0),
            (&wide, 0),
            (&spent, 0),
            ("ints 1 2 3 4 5 6 7", 0),
            ("ints 1 2 3 4 5 6", 0),
            ("words a a a a a a a", 0),
            ("words b b b b b b b", 0),
            // But a flag that no form declares is none in those that aren't read either.
            ("ints --bogus 1 2 3 4 5 6 7", 1),
            ("last 1 2 3 4 5 6 7 --x", 0),
            ("first --x 1 2 3 4 5 6 7", 0),
            ("first --xs 1 2 3 4 5 6 7", 1),
        ],
    );
}

/// A call is checked against the externs its words reach where it is written, once each of them
/// and the types they spread are declared. So are the words it hands on as a command, though
/// that they are one is known only later.
#[test]
fn a_strict_call_is_checked_against_the_externs_in_sight() {
    let unknown = ["nu::parser::unknown_flag"].as_slice();
    let handed = |call: &str| {
        format!(
            "extern --strict t [--b]
             extern --strict sudo [...later, ...command: string@command]
             def f [] {{ extern --strict t [--x]; {call} }}
             type later = (--user: string)
             extern --strict late [--y]"
        )
    };
    let wrapped = |call: &str| {
        format!(
            r#"extern --strict t [--b]; extern --strict "t sub" [--b]
               def f [] {{ extern --strict t [--x]; alias "t s" = t sub; {call} }}
               extern --strict wrap [...args: string@(argv-of t)]"#
        )
    };
    for (source, expected) in [
        (
            "def f [] { extern --strict t [--x]; t --x }; extern --strict t [--b]",
            &[][..],
        ),
        (
            "def f [] { extern --strict t [--x]; t --b }; extern --strict t [--b]",
            unknown,
        ),
        (
            r#"def f [] { extern --strict "t sub" [--x]; t sub --x }; extern --strict t [--b]"#,
            &[],
        ),
        ("def f [] { t --b }; extern --strict t [--b]", &[]),
        ("def f [] { t --x }; extern --strict t [--b]", unknown),
        (
            "def f [] { t --b }; extern --strict t [...later]; type later = (--b)",
            &[],
        ),
        (
            "def f [] { t --x }; extern --strict t [...later]; type later = (--b)",
            unknown,
        ),
        (
            r#"def f [] { extern --strict "t sub" [...later]; alias "t s" = t sub; t s --x }
               type later = (--x)"#,
            &[],
        ),
        // An alias is another name of its extern, whatever is declared to begin with that name.
        (
            r#"extern --strict git [--x]; alias g = git; def f [] { g --x; g --b }
               extern "g foo" []"#,
            unknown,
        ),
        (
            r#"extern --strict t []; extern --strict "t sub" [--x, --y]; alias "t s" = t sub --x
               t s --y; t s --b"#,
            unknown,
        ),
        (&handed("sudo t --x"), &[]),
        (&handed("sudo t --b"), unknown),
        (&handed("sudo late --y"), &[]),
        (&handed("sudo late --b"), unknown),
        (&wrapped("wrap --x"), &[]),
        (&wrapped("wrap --b"), unknown),
        (&wrapped("wrap s --b"), &[]),
        (&wrapped("wrap s --x"), unknown),
        // The same alias suffix belongs to two distinct families in the block.
        // Neither alias is in scope by the time the wrappers are declared.
        (
            r#"def f [] {
                   extern --strict "one sub" [--x]
                   extern --strict "two sub" [--y]
                   alias "one s" = one sub
                   alias "two s" = two sub
                   first-wrapper s --x
                   second-wrapper s --x
               }
               extern --strict first-wrapper [...args: string@(argv-of one)]
               extern --strict second-wrapper [...args: string@(argv-of two)]"#,
            unknown,
        ),
    ] {
        let errors = parse_source(source).1;
        let codes = Vec::from_iter(errors.iter().map(|error| {
            (error.code()).map_or_else(|| error.to_string(), |code| code.to_string())
        }));
        assert_eq!(codes, expected, "{source}: {errors:#?}");
    }
}

/// A positional written as a word is that word.
#[test]
fn a_literal_positional_is_its_word() {
    strict(
        r#"extern --strict t ["set" x: int]"#,
        &[("t set 1", 0), ("t bogus 1", 1)],
    );
}

/// An option of several words takes them all, though its first is attached to its name, and
/// one that takes a run of them takes one at least, though an option follows it.
#[test]
fn an_option_takes_its_words_attached_or_not() {
    strict(
        "extern --strict t [--pair: (a: int, b: int)]
         extern --strict v [--ids: ...int, --end]",
        &[
            ("t --pair 1 2", 0),
            ("t --pair=1 2", 0),
            ("t --pair=1", 1),
            ("t --pair=x 2", 1),
            // A word known only at run time is any value, and `...` any number of them.
            ("def f [x] { t --pair 1 $x }", 0),
            ("def f [x] { t --pair $x 2 }", 0),
            ("def f [x] { t --pair a $x }", 1),
            ("def f [x] { t --pair 1 ...$x }", 0),
            ("def f [x] { v --ids ...$x --end }", 0),
            ("v --ids 1 --end", 0),
            ("v --ids --end", 1),
        ],
    );
}

/// `--help` asks for help where it is an option: not as the value of one, nor after `--`, where
/// what the call lacks is still said.
#[test]
fn help_as_a_value_asks_for_nothing() {
    strict(
        "extern --strict t [--name: string, a: string, b: string]",
        &[("t --help", 0), ("t --name --help", 2), ("t -- --help", 1)],
    );
}

/// An error in a word is reported at the text it is in, though the word is quoted.
#[test]
fn an_error_in_a_quoted_word_is_reported_at_its_text() {
    let declarations = parse_ok(
        r#"extern --strict t [--n: int]
           extern --strict u [--p: [a: int ":" b: int]]"#,
    );
    for (call, at) in [
        (r#"t "--n=é""#, "é"),
        (r#"t --n="é""#, "é"),
        (r#"u "--p=1:é""#, "1:é"),
    ] {
        assert_eq!(reported_at(&declarations, call), [at], "{call}");
    }
}

/// A switch that overrides another leaves those it doesn't override, written in the same word.
#[test]
fn an_override_keeps_the_switches_it_does_not_override() {
    let shelf = Shelf::of("extern t [(-a | -b)*, -v, arg?: string]");
    for (line, expected) in [("t -av -b ⌶", "v b"), ("t -ab ⌶", "b"), ("t -a ⌶ -b", "a")] {
        let given: Vec<String> = (shelf.site(line).arguments.into_iter())
            .map(|given| given.parameter)
            .collect();
        assert_eq!(given.join(" "), expected, "{line}");
    }
}
