use super::*;
use nu_completion::Note;
use nu_protocol::RuleKind;

#[test]
fn a_word_is_checked_and_completed_by_its_grammar() {
    let declarations = r##"
        const PROTO = [http ftp sftp]
        type user = [user: string "@"]
        type port = [":" port: int]
        type target = [(...user)? host: string (...port)?]
        extern --strict ssh [target: target]
        extern --strict sed [script: ["s/" text "/" (text)? "/" flags: string@[g i p]]]
        extern --strict curl [url: [proto: string@$PROTO "://" host: string]]
        type expr = [(text | "#{" cond "}")*]
        type cond = ["?" test "," expr "," expr | name: string@[pane_current_command session]]
        type test = ["#{==:" expr "," expr "}" | expr]
        extern tmux [-F: expr]"##;
    strict(
        declarations,
        &[
            ("ssh alice@example:22", 0),
            ("ssh user@héllo:8080", 0),
            ("ssh alice@example:x", 1),
            ("sed s/a/b/g", 0),
            ("sed s/a/b/x", 1),
            ("curl sftp://box", 0),
            ("curl bogus://box", 1),
        ],
    );
    Shelf::of(declarations).offers(&[
        ("ssh al⌶", ": @"),
        ("ssh alice@ex⌶", ":"),
        ("sed s/a/b/⌶", "g i p"),
        ("curl sf⌶", "sftp"),
        ("curl sftp⌶", "://"),
        ("tmux -F '#{?#{==:#{pane_cur⌶", "pane_current_command"),
    ]);
}

#[test]
fn an_offer_replaces_what_is_typed_of_it() {
    let shelf = Shelf::of(
        r#"def ports [] { [] }
           type target = [(user: string "@")? host: string ":" port: string@ports.port]
           extern conn [target?: target, --target: target, --opt: string@['val with 🦀' 'a"b_ok' plain]]"#,
    )
    .table("ports", "port", "80, 8080");
    for (line, value, spliced) in [
        ("conn user@héllo:80⌶", "8080", "conn user@héllo:8080"),
        (
            "conn --target=\"user@héllo:⌶",
            "80",
            "conn --target=\"user@héllo:80",
        ),
        ("conn --opt=pl⌶", "plain", "conn --opt=plain"),
        ("conn --opt pl⌶ain", "plain", "conn --opt plain"),
    ] {
        let text = shelf.offer(line, value).splice_into(&line.replace('⌶', ""));
        assert_eq!(text, spliced, "{line}");
    }
}

#[test]
fn a_flag_takes_its_value_in_each_way_it_is_declared_to() {
    let declarations = "type flags = ((
            --type(-t): string@[f d] | --color[=]: string@[auto always never] | --print)*)
        extern --strict find [...flags]
        extern --strict srv [--verbose(-v), --port(-p): string@[80 443]]";
    strict(
        declarations,
        &[
            ("find --type=f -t=d", 0),
            ("find --type f -td --print", 0),
            ("find --color --color=always", 0),
            ("find --type=bad", 1),
            ("find --color=bad", 1),
            ("srv -vp=80", 0),
            ("srv -p=81", 1),
        ],
    );
    Shelf::of(declarations).offers(&[
        ("find --ty⌶", "--type --type=d --type=f"),
        ("find --type=⌶", "d f"),
        ("find --color=a⌶", "always auto"),
        ("srv -p=⌶", "443 80"),
        ("srv -vp=⌶", "443 80"),
    ]);
}

/// The rules of the first reading of an extern of `parameters`: `ExactlyOne a b`.
fn rules(parameters: &str) -> Vec<String> {
    let shelf = Shelf::of(&format!("extern tool [{parameters}]"));
    let view = &shelf.readings("tool")[0];
    let names = |options: &[usize]| {
        let names = options.iter().map(|&i| view.options[i].name.as_str());
        names.collect::<Vec<_>>().join(" ").replace("--", "")
    };
    // A rule of alternatives of several options each shows them, between `|`.
    let rules = view
        .rules
        .iter()
        .map(|rule| match rule.branches.as_slice() {
            [] => format!("{:?} {}", rule.kind, names(&rule.group)),
            branches => {
                let branches = branches.iter().map(|branch| names(branch));
                format!(
                    "{:?} {}",
                    rule.kind,
                    branches.collect::<Vec<_>>().join(" | ")
                )
            }
        });
    rules.collect()
}

#[test]
fn a_group_says_which_flags_go_together() {
    for (parameters, expected) in [
        ("(--a | --b)", &["ExactlyOne a b"][..]),
        ("(--a | --b)?", &["AtMostOne a b"]),
        ("(--a | --b)+", &["AtLeastOne a b"]),
        ("(--a | --b)*", &["Overrides a b"]),
        ("((--a | --b))+", &["AtLeastOne a b"]),
        ("(--exclude: string | file: path)+", &[]),
        ("(--a | --b | (--c)?)", &["AtMostOne a b c"]),
        (
            "((--a | --b) --x | --c)",
            &["AtMostOne a b", "ExactlyOne a b x | c"],
        ),
        ("((--a | --b) --x)?, file: path", &["AtMostOne a b"]),
        (
            "(--[no-]color | --plain)",
            &[
                "Overrides color no-color",
                "ExactlyOne color no-color | plain",
            ],
        ),
    ] {
        assert_eq!(rules(parameters), expected, "{parameters}");
    }
}

#[test]
fn a_flag_a_rule_rejects_is_offered_with_the_reason() {
    let shelf = Shelf::of(
        "@requires [--tls-cert] [--tls]
         extern srv [(--http | --grpc)?, --tls, --tls-cert: path, --once]
         @global [--verbose]
         extern app [--verbose(-v)]
         extern 'app run' [(--json(-j) | --yaml)?, --pretty, --tag*: string, --version(-v)]",
    );
    let blocked = |line: &str| -> Vec<String> {
        let answer = shelf.answer(line);
        let offers = answer.offers().map(|(_, offer)| match &offer.blocked_by {
            None => offer.value.clone(),
            Some(reason) => format!("{}: {reason}", offer.value),
        });
        offers.collect()
    };
    assert_eq!(
        blocked("srv --http --once --⌶"),
        [
            "--grpc: conflicts with --http",
            "--tls",
            "--tls-cert: requires --tls"
        ]
    );
    assert_eq!(
        blocked("app run -j --⌶"),
        [
            "--yaml: conflicts with --json",
            "--pretty",
            "--tag",
            "--version",
            "--verbose"
        ]
    );
    // `-v` is the subcommand's own, so its global namesake is still to give.
    assert_eq!(
        blocked("app run -v --⌶"),
        ["--json", "--yaml", "--pretty", "--tag", "--verbose"]
    );

    let pending = shelf.answer("srv --tls-cert x --⌶");
    let mut notes = pending.sections.iter().flat_map(|section| &section.notes);
    assert!(notes.any(|note| matches!(note, Note::MissingObligation(RuleKind::Requires, _))));
}

/// The title of the group each flag of `source`'s `tool` is offered under.
fn titles(source: &str) -> Vec<String> {
    let shelf = Shelf::of(source);
    let answer = shelf.answer("tool --⌶");
    let titles = answer.offers().map(|(_, offer)| {
        let title = offer.group_title.as_deref().unwrap_or("-");
        format!("{}: {title}", offer.value)
    });
    titles.collect()
}

#[test]
fn flags_are_offered_under_the_name_of_the_type_they_come_from() {
    assert_eq!(
        titles(
            "# Diff options
             type diff-flags = (--stat)
             type common_output-flags = (--quiet)
             extern tool [...diff-flags, ...common_output-flags, --local]"
        ),
        [
            "--stat: Diff options",
            "--quiet: common output flags",
            "--local: -"
        ]
    );
}

#[test]
fn a_type_spread_twice_is_read_once() {
    let shelf = Shelf::of(
        "type base = (--shared)
         type left-flags = ((...base | --left)*)
         type right-flags = ((...base | --right)*)
         type both = ((...left-flags | ...right-flags)*)
         extern words [...both]
         type common = (--verbose, --tag*: string)
         type alpha = (...common, --alpha)
         type beta = (...common, --beta)
         extern tool [...alpha, ...beta, (--from-file: path | text: string), a?: string, b?: string]",
    );
    shelf.offers(&[
        ("words --left --⌶", "--left --right --shared"),
        ("tool --⌶", "--alpha --beta --from-file --tag --verbose"),
        (
            "tool --tag x --verbose --⌶",
            "--alpha --beta --from-file --tag",
        ),
    ]);
    let counts = shelf
        .readings("tool")
        .into_iter()
        .map(|view| (view.options.len(), view.positionals.len()));
    assert_eq!(counts.collect::<Vec<_>>(), [(5, 2), (4, 3)]);
}

#[test]
fn a_running_provider_is_said_to_load() {
    let mut shelf = Shelf::of("def slow [] { [] }; extern tool [name: string@slow.name]");
    shelf.tables.insert("slow".into(), None);
    let answer = shelf.answer("tool ⌶");
    assert!(answer.sections[0].loading);
    assert_eq!(answer.sections[0].verdict, Verdict::Empty("refreshing"));
}
