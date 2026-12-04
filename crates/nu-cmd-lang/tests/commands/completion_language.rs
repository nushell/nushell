//! Parsing the completion language in `extern`, `type`, sources and attributes.

use nu_parser::parse;
use nu_protocol::{
    BuiltinTable, Completion, Delegation, Element, ElementKind, ExternDecl, ExternRuleKind,
    FlagSpec, FlagValue, GlobalFlags, Hole, LedgerOp, ParseError, RefreshPolicy, Repeat, RoutePart,
    Sequence, SequenceBuiltin, Signature, Span, SpellingPart, SyntaxShape, TableRef,
    engine::{Command, EngineState, StateWorkingSet},
};
use std::time::Duration;

/// Parse `source` into a fresh engine, returning the engine with the definitions merged and the
/// errors reported.
fn parse_source(source: &str) -> (EngineState, Vec<ParseError>) {
    let mut engine_state = nu_cmd_lang::create_default_context();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);
    let errors = working_set.parse_errors.clone();
    let delta = working_set.render();
    engine_state.merge_delta(delta).expect("merge");
    (engine_state, errors)
}

/// Parse `source`, which must have no errors.
fn parse_ok(source: &str) -> EngineState {
    let (engine_state, errors) = parse_source(source);
    assert!(errors.is_empty(), "unexpected errors: {errors:#?}");
    engine_state
}

fn errors(source: &str) -> Vec<ParseError> {
    parse_source(source).1
}

fn decl<'a>(engine_state: &'a EngineState, name: &str) -> &'a dyn Command {
    let decl_id = engine_state
        .find_decl(name.as_bytes(), &[])
        .unwrap_or_else(|| panic!("`{name}` is not declared"));
    engine_state.get_decl(decl_id)
}

fn signature(engine_state: &EngineState, name: &str) -> Signature {
    decl(engine_state, name).signature()
}

fn extern_decl<'a>(engine_state: &'a EngineState, name: &str) -> &'a ExternDecl {
    decl(engine_state, name)
        .as_extern()
        .unwrap_or_else(|| panic!("`{name}` is not an extern"))
}

fn body<'a>(engine_state: &'a EngineState, name: &str) -> &'a [Element] {
    &extern_decl(engine_state, name).readings[0].elements
}

fn text(engine_state: &EngineState, span: Span) -> String {
    String::from_utf8_lossy(engine_state.get_span_contents(span)).into_owned()
}

fn hole(element: &Element) -> &Hole {
    match &element.kind {
        ElementKind::Hole(hole) => hole,
        other => panic!("expected a hole, got {other:?}"),
    }
}

fn flag(element: &Element) -> &FlagSpec {
    match &element.kind {
        ElementKind::Flag(flag) => flag,
        other => panic!("expected a flag, got {other:?}"),
    }
}

fn alias_sequence(engine_state: &EngineState, name: &str) -> Sequence {
    let id = engine_state
        .find_type_alias(name.as_bytes(), &[])
        .unwrap_or_else(|| panic!("no type `{name}`"));
    match &engine_state.get_type_alias(id).shape {
        SyntaxShape::Sequence(seq) => (**seq).clone(),
        other => panic!("expected a sequence alias for `{name}`, got {other:?}"),
    }
}

fn alias_shape(engine_state: &EngineState, name: &str) -> SyntaxShape {
    let id = engine_state
        .find_type_alias(name.as_bytes(), &[])
        .unwrap_or_else(|| panic!("no type `{name}`"));
    engine_state.get_type_alias(id).shape.clone()
}

fn alias_name(engine_state: &EngineState, shape: &SyntaxShape) -> String {
    match shape.strip_completion() {
        SyntaxShape::TypeRef(id) => engine_state.get_type_alias(*id).name.clone(),
        other => panic!("expected an alias, got {other:?}"),
    }
}

fn has_error(errors: &[ParseError], code: &str) -> bool {
    use miette::Diagnostic;
    errors
        .iter()
        .any(|error| error.code().is_some_and(|c| c.to_string() == code))
}

#[test]
fn classic_extern_keeps_its_signature() {
    let engine_state = parse_ok(
        "extern cmd [
            --jobs(-j): int  # how many
            --verbose        # say more
            -Z: string@[a b]
            name?: string
            ...rest: int
        ]",
    );
    let signature = signature(&engine_state, "cmd");
    let jobs = &signature.named[0];
    assert_eq!(
        (jobs.long.as_str(), jobs.short, jobs.arg.clone()),
        ("jobs", Some('j'), Some(SyntaxShape::Int))
    );
    assert_eq!(jobs.desc, "how many");
    assert_eq!(signature.named[1].long, "verbose");
    assert_eq!(signature.named[1].arg, None);
    assert_eq!(signature.named[2].short, Some('Z'));
    assert!(matches!(
        signature.named[2].completion,
        Some(Completion::List(_))
    ));
    assert_eq!(signature.optional_positional[0].name, "name");
    let rest = signature.rest_positional.as_ref().expect("rest");
    assert_eq!(
        (rest.name.as_str(), &rest.shape),
        ("rest", &SyntaxShape::Int)
    );
    assert_eq!(body(&engine_state, "cmd").len(), 5);
}

#[test]
fn ssh_reads_its_destination_through_a_type() {
    let engine_state = parse_ok(
        r#"
        def ssh-hosts [] { [[user host]; [alice prod]] }
        type ssh-target = [(user: string@ssh-hosts.user "@")? host: string@ssh-hosts.host (":" port: int)?]
        export extern ssh [
          destination: ssh-target
          -J: list<ssh-target>
          -o*: record<ControlMaster: string@[yes no ask auto autoask], Compression: bool, IdentityFile: path>
          -i*: path, -p: int, -v*
          ...command: string@(remote destination)
        ]
        "#,
    );
    let ssh = signature(&engine_state, "ssh");
    let body = body(&engine_state, "ssh");

    let destination = hole(&body[0]);
    assert_eq!(alias_name(&engine_state, &destination.shape), "ssh-target");
    assert_eq!(ssh.required_positional[0].shape, SyntaxShape::String);

    let jump = flag(&body[1]);
    assert_eq!(jump.text(), "-J");
    let FlagValue::Value(jump_ty) = &jump.value else {
        panic!("expected list<ssh-target>, got {:?}", jump.value);
    };
    let SyntaxShape::List(inner) = &jump_ty.item else {
        panic!("expected list<ssh-target>, got {:?}", jump_ty.item);
    };
    assert_eq!(alias_name(&engine_state, inner), "ssh-target");

    let options = flag(&body[2]);
    assert!(options.repeatable.is_some());
    let FlagValue::Value(opt_ty) = &options.value else {
        panic!("expected a record");
    };
    let SyntaxShape::Record(fields) = &opt_ty.item else {
        panic!("expected a record, got {:?}", opt_ty.item);
    };
    let keys: Vec<_> = fields.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(keys, ["ControlMaster", "Compression", "IdentityFile"]);
    assert!(matches!(
        fields
            .iter()
            .next()
            .expect("field")
            .1
            .completion()
            .map(|c| &c.item),
        Some(Completion::List(_))
    ));

    assert!(flag(&body[3]).repeatable.is_some());
    assert!(matches!(flag(&body[5]).value, FlagValue::Switch));
    let command = hole(&body[6]);
    assert!(command.rest);
    assert!(matches!(
        command.shape.completion().map(|c| &c.item),
        Some(Completion::Delegation(Delegation::Remote { destination: Some(name) })) if name.item == "destination"
    ));

    // Classic one-letter spellings reach the signature, as Nushell calls them.
    let shorts: Vec<_> = ssh.named.iter().filter_map(|flag| flag.short).collect();
    assert_eq!(shorts, ['J', 'o', 'i', 'p', 'v']);
    assert_eq!(ssh.named[0].arg, Some(SyntaxShape::String));

    // The type's sequence keeps every part with its span.
    let target = alias_sequence(&engine_state, "ssh-target");
    let elements = &target.branches[0].elements;
    let ElementKind::Group(user) = &elements[0].kind else {
        panic!("expected a group");
    };
    assert_eq!(user.repeat, Repeat::Optional);
    assert_eq!(text(&engine_state, user.repeat_span.expect("?")), "?");
    let user_hole = hole(&user.body.branches[0].elements[0]);
    let name = user_hole.name.as_ref().expect("named");
    assert_eq!(text(&engine_state, name.span), "user");
    assert_eq!(text(&engine_state, user_hole.shape_span), "string");
    let completion = user_hole.shape.completion().expect("source");
    assert_eq!(text(&engine_state, completion.span), "@ssh-hosts.user");
    let Completion::Table(source) = &completion.item else {
        panic!("expected a table source");
    };
    assert!(matches!(source.table, TableRef::Provider(_)));
    assert_eq!(text(&engine_state, source.table_span), "ssh-hosts");
    assert_eq!(
        source.column.as_ref().map(|c| c.item.as_str()),
        Some("user")
    );
    let at = &user.body.branches[0].elements[1];
    assert!(matches!(&at.kind, ElementKind::Literal(literal) if literal == "@"));
    assert_eq!(text(&engine_state, at.span), "\"@\"");
}

#[test]
fn unnamed_hole_joins_by_its_column() {
    let engine_state = parse_ok(
        "def procs [] { [[pid user]; [1 root]] }
        export extern ps [-u: list<string@procs.user>, -p: list<int@procs.pid>]",
    );
    let FlagValue::Value(ty) = &flag(&body(&engine_state, "ps")[0]).value else {
        panic!("expected a value");
    };
    assert_eq!(ty.item.table_column(), Some("user"));
}

#[test]
fn types_refer_to_each_other_in_any_order() {
    let engine_state = parse_ok(
        r##"
        def tmux-variables [] { [pane_current_command] }
        type tmux-format = [(text | "#{" tmux-expr "}")*]
        type tmux-expr = string@tmux-variables
                       | ["?" tmux-expr "," tmux-format "," tmux-format]
                       | [("==" | "!=") ":" tmux-expr "," tmux-expr]
        extern tmux [-F: tmux-format]
        "##,
    );
    let format = alias_sequence(&engine_state, "tmux-format");
    let ElementKind::Group(group) = &format.branches[0].elements[0].kind else {
        panic!("expected a group");
    };
    assert_eq!(group.repeat, Repeat::ZeroOrMore);
    assert_eq!(group.body.branches.len(), 2);
    assert!(matches!(
        hole(&group.body.branches[0].elements[0]).shape,
        SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text)
    ));
    let expr = &group.body.branches[1].elements[1];
    assert_eq!(alias_name(&engine_state, &hole(expr).shape), "tmux-expr");

    let expr = alias_sequence(&engine_state, "tmux-expr");
    assert_eq!(expr.branches.len(), 3);
    assert!(matches!(
        hole(&expr.branches[0].elements[0])
            .shape
            .completion()
            .map(|c| &c.item),
        Some(Completion::Command(_))
    ));
    assert_eq!(
        alias_name(&engine_state, &hole(&expr.branches[1].elements[1]).shape),
        "tmux-expr"
    );
    assert_eq!(
        alias_name(&engine_state, &hole(&expr.branches[1].elements[3]).shape),
        "tmux-format"
    );
}

#[test]
fn types_hold_flags_and_delegations() {
    let engine_state = parse_ok(
        r#"
        type find-expr = [find-term (("-o" | "-a")? find-term)*]
        type find-term = ["!" find-term] | ["(" find-expr ")"] | [-name: glob] | [-type: string@[f d l]]
                       | [-newer: path] | [-exec: string@(command --until [";" "+"])] | [-print] | [-delete]
        export extern find [...start: path, ...expr: find-expr]
        "#,
    );
    let term = alias_sequence(&engine_state, "find-term");
    assert_eq!(term.branches.len(), 8);
    let name = flag(&term.branches[2].elements[0]);
    assert_eq!(name.text(), "-name");
    assert!(matches!(
        &name.value,
        FlagValue::Value(ty) if ty.item == SyntaxShape::GlobPattern
    ));
    let exec = flag(&term.branches[5].elements[0]);
    let FlagValue::Value(ty) = &exec.value else {
        panic!("expected a value");
    };
    assert_eq!(
        ty.item.completion().map(|c| &c.item),
        Some(&Completion::Delegation(Delegation::Command {
            until: vec![";".into(), "+".into()],
            repeat: false,
            lazy: false,
            placeholder: None,
        }))
    );
    assert!(matches!(
        flag(&term.branches[6].elements[0]).value,
        FlagValue::Switch
    ));
}

#[test]
fn flags_are_spelled_as_the_program_spells_them() {
    let engine_state = parse_ok(
        r#"extern tool [
            --[no-]track(-t)
            --color[=]: string@[always never auto]
            -I*: directory
            --files: ...path
            --arg*: [name: string, value: string]
            -L<dir>: directory
            -std=<std>: string@[c11 c17]
            "-c:<stream: string@[v a]>": string
            +<toolchain>: string
            /MIR
            -exec
            source: path
            --
            target: path
        ]"#,
    );
    let tool = signature(&engine_state, "tool");
    let body = body(&engine_state, "tool");

    let track = flag(&body[0]);
    assert_eq!(track.text(), "--track");
    assert_eq!(
        text(&engine_state, track.negatable.expect("[no-]")),
        "[no-]"
    );
    assert_eq!(track.short.as_ref().map(|s| s.item), Some('t'));
    assert_eq!(track.spellings(), ["--track", "--no-track", "-t"]);

    let color = flag(&body[1]);
    assert_eq!(
        text(&engine_state, color.optional_attached.expect("[=]")),
        "[=]"
    );
    assert!(flag(&body[2]).repeatable.is_some());
    assert!(matches!(flag(&body[3]).value, FlagValue::Variadic(_)));
    let FlagValue::Words(words) = &flag(&body[4]).value else {
        panic!("expected words");
    };
    let names: Vec<_> = words
        .iter()
        .map(|hole| hole.name.as_ref().expect("named").item.as_str())
        .collect();
    assert_eq!(names, ["name", "value"]);

    let glued = flag(&body[5]);
    assert_eq!(glued.text(), "-L<dir>");
    assert_eq!(glued.leading_text(), "-L");
    assert!(
        matches!(&glued.spelling[1], SpellingPart::Hole(hole) if text(&engine_state, hole.name.as_ref().expect("named").span) == "dir")
    );
    assert_eq!(flag(&body[6]).name(), "std");
    let stream = flag(&body[7]);
    assert_eq!(stream.text(), "-c:<stream>");
    assert_eq!(
        text(&engine_state, stream.span),
        "\"-c:<stream: string@[v a]>\""
    );
    assert_eq!(flag(&body[8]).text(), "+<toolchain>");
    assert_eq!(flag(&body[9]).text(), "/MIR");
    assert_eq!(flag(&body[10]).text(), "-exec");
    assert!(matches!(body[12].kind, ElementKind::Terminator));

    // Only the classic spellings are Nushell flags; the others pass through as written.
    let named: Vec<_> = tool
        .named
        .iter()
        .map(|flag| match flag.short {
            Some(short) if flag.long.is_empty() => format!("-{short}"),
            _ => format!("--{}", flag.long),
        })
        .collect();
    assert_eq!(named, ["--track", "--no-track", "-I"]);
    let positionals: Vec<_> = tool
        .required_positional
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(positionals, ["source"]);
    assert_eq!(tool.optional_positional[0].name, "target");
}

#[test]
fn groups_carry_their_cardinality() {
    let engine_state = parse_ok(
        r#"
        def git-refs []: nothing -> table<name: string, kind: string> { [[name kind]; [main branch]] }
        export extern "git switch" [branch?: string@git-refs.name(kind: branch), (--create(-c): string | --detach(-d))?, --[no-]track(-t)]
        "#,
    );
    let switch = signature(&engine_state, "git switch");
    let switch_ext = extern_decl(&engine_state, "git switch");
    let body = &switch_ext.readings[0].elements;
    let branch = hole(&body[0]);
    assert!(branch.optional);
    let Some(Completion::Table(source)) = branch.shape.completion().map(|c| &c.item) else {
        panic!("expected a table");
    };
    assert_eq!(source.fixed[0].column.item, "kind");
    assert_eq!(source.fixed[0].value.item, "branch");
    assert_eq!(text(&engine_state, source.fixed[0].value.span), "branch");

    let ElementKind::Group(group) = &body[1].kind else {
        panic!("expected a group");
    };
    assert_eq!(group.repeat, Repeat::Optional);
    assert_eq!(group.body.branches.len(), 2);
    let longs: Vec<_> = switch.named.iter().map(|flag| flag.long.as_str()).collect();
    assert_eq!(longs, ["create", "detach", "track", "no-track"]);
    let words: Vec<_> = switch_ext
        .route
        .iter()
        .map(|part| match part {
            RoutePart::Word(word) => word.item.as_str(),
            other => panic!("expected a word, got {other:?}"),
        })
        .collect();
    assert_eq!(words, ["git", "switch"]);
}

#[test]
fn sources_of_every_kind() {
    let engine_state = parse_ok(
        r#"
        const codecs = [[ext codec]; [webm vp9]]
        const words = [a b]
        extern ld [...args: string]
        extern cc [
            -a: string@$codecs.codec(ext: webm)
            -b: string@$words
            -c: string@hosts
            -d: string@(labels streams --declare)
            -e: string@(argv-of ld --split ",")
            -f: string@(script sh)
            -g: string@command
            -h: string@(command --lazy)
            -k: string@ld
            -l: string@none
            "-Wl,<args>": list<ld>
        ]
        "#,
    );
    let cc_body = body(&engine_state, "cc");
    let completion = |index: usize| match &flag(&cc_body[index]).value {
        FlagValue::Value(ty) => ty.item.completion().map(|c| c.item.clone()),
        other => panic!("expected a value, got {other:?}"),
    };
    let Some(Completion::Table(codecs)) = completion(0) else {
        panic!("expected a const table");
    };
    assert!(matches!(codecs.table, TableRef::Const(_)));
    assert_eq!(text(&engine_state, codecs.table_span), "$codecs");
    assert!(matches!(completion(1), Some(Completion::List(_))));
    assert!(matches!(
        completion(2),
        Some(Completion::Table(table)) if table.table == TableRef::Builtin(BuiltinTable::Hosts)
    ));
    assert!(matches!(
        completion(3),
        Some(Completion::Ledger(ledger)) if ledger.name.item == "streams" && ledger.op == LedgerOp::Declare
    ));
    assert!(matches!(
        completion(4),
        Some(Completion::Delegation(Delegation::ArgvOf { command, split: Some(split) })) if command.item == "ld" && split == ","
    ));
    assert!(matches!(
        completion(5),
        Some(Completion::Delegation(Delegation::Script { shell })) if shell.item == "sh"
    ));
    assert!(matches!(
        completion(6),
        Some(Completion::Delegation(Delegation::Command {
            lazy: false,
            ..
        }))
    ));
    assert!(matches!(
        completion(7),
        Some(Completion::Delegation(Delegation::Command {
            lazy: true,
            ..
        }))
    ));
    assert!(matches!(completion(8), Some(Completion::Command(_))));
    assert!(matches!(
        completion(9),
        Some(Completion::Table(table)) if table.table == TableRef::Builtin(BuiltinTable::None)
    ));
    let wl = flag(&cc_body[10]);
    let SyntaxShape::List(inner) = &wl.value_hole().expect("a glued list").shape else {
        panic!("expected list<ld>");
    };
    assert_eq!(**inner, SyntaxShape::ExternArgv("ld".into()));
}

#[test]
fn same_name_externs_are_readings() {
    let engine_state = parse_ok(
        "def procs [] { [[pid user]; [1 root]] }
        export extern ps [-e, -f, -u: list<string@procs.user>, -p: list<int@procs.pid>]
        export extern ps [bundle: [(string@[a u x e f l w])+], ...pids: int@procs.pid]
        export extern ps [--help]",
    );
    let ps = extern_decl(&engine_state, "ps");
    assert_eq!(ps.readings.len(), 3);
    assert_eq!(flag(&ps.readings[0].elements[0]).text(), "-e");
    assert_eq!(
        hole(&ps.readings[1].elements[0])
            .name
            .as_ref()
            .expect("named")
            .item,
        "bundle"
    );
    assert_eq!(flag(&ps.readings[2].elements[0]).text(), "--help");
}

#[test]
fn an_inner_block_shadows_instead_of_adding_a_reading() {
    let engine_state = parse_ok(
        "extern sudo [-u: string]
        do { extern sudo [-g: string] }",
    );
    assert_eq!(extern_decl(&engine_state, "sudo").readings.len(), 1);
}

#[test]
fn routes_have_sections_holes_and_types() {
    let engine_state = parse_ok(
        r#"
        def git-refs []: nothing -> table<name: string> { [[name]; [main]] }
        type ff-output = [(-f: string | -c: string)* out: text]
        extern iptables [--table(-t): string, --match(-m)*: string, --protocol(-p): string]
        extern "iptables -m state" [--state: list<string@[NEW ESTABLISHED]>]
        extern "iptables --match tcp" [--dport: int]
        extern git [--version]
        extern "git checkout <branch: string@git-refs.name>" [--force]
        extern "git checkout --" [...paths: path]
        extern "ff-output -f mp4" [-movflags: string]
        "#,
    );
    let state = extern_decl(&engine_state, "iptables -m state");
    let route = &state.route;
    assert!(matches!(&route[0], RoutePart::Word(word) if word.item == "iptables"));
    assert!(matches!(
        &route[1],
        RoutePart::Flag { flag, value: Some(value) } if flag.item == "-m" && value.item == "state"
    ));
    assert!(state.is_section());

    let checkout = extern_decl(&engine_state, "git checkout <branch: string@git-refs.name>");
    let RoutePart::Hole { hole: branch, .. } = &checkout.route[2] else {
        panic!("expected a hole");
    };
    assert_eq!(branch.join_key(), Some("branch"));
    assert_eq!(
        text(&engine_state, branch.name.as_ref().expect("named").span),
        "branch"
    );

    let paths = extern_decl(&engine_state, "git checkout --");
    assert!(matches!(paths.route[2], RoutePart::Terminator(_)));

    let mp4 = extern_decl(&engine_state, "ff-output -f mp4");
    assert!(matches!(mp4.route[0], RoutePart::Type(_)));
}

/// A hole in a route's name may fix columns and list values: its brackets are not parameters
/// written against the name.
#[test]
fn a_route_hole_may_fix_columns() {
    let engine_state = parse_ok(
        r#"
        def git-refs []: nothing -> table<name: string, kind: string> { [] }
        extern git [--version]
        extern "git checkout <branch: string@git-refs.name(kind: branch)>" [--force]
        extern "git switch <mode: string@[fast slow]>" [--force]
        "#,
    );
    let checkout = extern_decl(
        &engine_state,
        "git checkout <branch: string@git-refs.name(kind: branch)>",
    );
    let RoutePart::Hole { hole: branch, .. } = &checkout.route[2] else {
        panic!("expected a hole");
    };
    let Some(Completion::Table(source)) = branch.shape.completion().map(|c| &c.item) else {
        panic!("expected a table source");
    };
    assert_eq!(source.fixed[0].column.item, "kind");
    assert_eq!(source.fixed[0].value.item, "branch");
    assert!(matches!(
        extern_decl(&engine_state, "git switch <mode: string@[fast slow]>").route[2],
        RoutePart::Hole { .. }
    ));

    // A def's name still may not run into its parameters.
    let reported = errors("def \"a<b\"[] {}");
    assert!(!reported.is_empty());
}

#[test]
fn a_section_flag_must_be_declared_on_the_parent() {
    let reported = errors(
        "extern iptables [--table(-t): string]
        extern \"iptables -m state\" [--state: string]",
    );
    assert!(
        has_error(&reported, "nu::parser::route_flag_not_declared"),
        "{reported:#?}"
    );

    let reported = errors(
        "type ff-output = [(-f: string)* out: text]
        extern \"ff-output -x mp4\" [-movflags: string]",
    );
    assert!(
        has_error(&reported, "nu::parser::route_flag_not_declared"),
        "{reported:#?}"
    );
}

#[test]
fn attributes_describe_the_extern() {
    let engine_state = parse_ok(
        "def git-aliases [] { [[name expansion]; [co checkout]] }
        @alias [neww]
        @prefix
        @no-terminator
        @bundle
        @expand git-aliases
        @at-most-one [--oneline --format]
        @last-wins [-m]
        extern tool [--oneline, --format: string, --match(-m)*: string]",
    );
    let tool = extern_decl(&engine_state, "tool");
    assert_eq!(tool.aliases[0].item, "neww");
    assert!(tool.prefix && tool.no_terminator && tool.bundle);
    assert!(tool.expand.is_some());
    assert!(matches!(
        &tool.readings[0].rules[0].kind,
        ExternRuleKind::AtMostOne(flags) if flags == &["--oneline", "--format"]
    ));
    assert_eq!(tool.readings[0].last_wins[0].item, "-m");
}

#[test]
fn global_and_requires_attributes_parse_and_validate() {
    let engine_state = parse_ok(
        "
        @global [-n --context]
        @requires [--follow] [--since]
        extern kubectl [
            --namespace(-n): string
            --context: string
            --follow
            --since: string
        ]
        ",
    );
    let kubectl = extern_decl(&engine_state, "kubectl");
    assert!(matches!(
        &kubectl.global,
        GlobalFlags::Flags(flags)
            if flags.iter().map(|f| f.item.as_str()).collect::<Vec<_>>() == ["-n", "--context"]
    ));
    assert!(matches!(
        &kubectl.readings[0].rules[0].kind,
        ExternRuleKind::Requires { when, needs }
            if when == &["--follow"] && needs == &["--since"]
    ));

    // Undeclared flags in `@global [...]` and `@requires` are rejected.
    assert!(!errors("@global [--missing]\nextern tool [--ok]").is_empty());
    assert!(!errors("@requires [--missing] [--ok]\nextern tool [--ok]").is_empty());
    assert!(!errors("@requires [--ok] [--missing]\nextern tool [--ok]").is_empty());
}

#[test]
fn quoted_route_name_with_brackets_is_not_treated_as_params_in_name() {
    let engine_state = parse_ok(
        r#"
        extern z []
        extern "z import <s: string@[a b]>" [--flag]
        "#,
    );
    let import = extern_decl(&engine_state, "z import <s: string@[a b]>");
    assert!(matches!(import.route.get(2), Some(RoutePart::Hole { .. })));
}

#[test]
fn hide_removes_extern_from_family_index() {
    let engine_state = parse_ok(
        r#"
        extern mytool [--foo]
        extern "mytool sub" [--bar]
        hide mytool
        "#,
    );
    let working_set = StateWorkingSet::new(&engine_state);
    let family = working_set.user_extern_family(b"mytool");
    let names: Vec<String> = family
        .iter()
        .map(|(n, _)| String::from_utf8_lossy(n).into_owned())
        .collect();
    assert_eq!(names, ["mytool sub"]);
}

#[test]
fn attributes_name_declared_flags() {
    let errors = errors("@last-wins [-x]\nextern tool [--match(-m)*: string]");
    assert!(!errors.is_empty());
}

#[test]
fn extern_attributes_do_not_apply_to_a_def() {
    let errors = errors("@prefix\ndef tool [] {}");
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("only applies to an `extern`")),
        "{errors:#?}"
    );
}

#[test]
fn refresh_says_when_rows_go_stale() {
    let cases = [
        ("@refresh once", RefreshPolicy::Once),
        ("@refresh live", RefreshPolicy::Live),
        (
            "@refresh 30sec",
            RefreshPolicy::Ttl(Duration::from_secs(30)),
        ),
        (
            "@refresh --watch [.git/HEAD]",
            RefreshPolicy::Watch {
                paths: vec![".git/HEAD".into()],
                ttl: None,
            },
        ),
        (
            "@refresh 2min --watch [a b]",
            RefreshPolicy::Watch {
                paths: vec!["a".into(), "b".into()],
                ttl: Some(Duration::from_secs(120)),
            },
        ),
    ];
    for (attribute, policy) in cases {
        let engine_state = parse_ok(&format!("{attribute}\ndef provider [] {{ [] }}"));
        assert_eq!(
            decl(&engine_state, "provider").refresh_policy(),
            Some(&policy),
            "{attribute}"
        );
    }
    assert!(!errors("@refresh live --watch [a]\ndef provider [] { [] }").is_empty());
    assert!(!errors("@refresh soon\ndef provider [] { [] }").is_empty());
    assert!(!errors("@refresh once\nextern tool []").is_empty());
}

#[test]
fn unknown_columns_are_reported() {
    let provider = "def git-refs []: nothing -> table<name: string, kind: string> { [] }\n";
    let errors_of = |body: &str| errors(&format!("{provider}{body}"));
    assert!(has_error(
        &errors_of("extern git [b: string@git-refs.nmae]"),
        "nu::parser::unknown_source_column"
    ));
    assert!(has_error(
        &errors_of("extern git [b: string@git-refs.name(knd: branch)]"),
        "nu::parser::unknown_source_column"
    ));
    assert!(has_error(
        &errors("const t = [[a b]; [1 2]]\nextern x [y: string@$t.c]"),
        "nu::parser::unknown_source_column"
    ));
    // A provider without a declared table is not checked.
    assert!(errors("def p [] { [] }\nextern x [y: string@p.anything]").is_empty());
}

#[test]
fn joined_columns_agree_with_their_holes() {
    let source = "def procs []: nothing -> table<pid: int, user: string> { [] }
        extern kill [-u: string@procs.user, pid: string]";
    assert!(has_error(&errors(source), "nu::parser::join_type_mismatch"));
    let source = "def procs []: nothing -> table<pid: int, user: string> { [] }
        extern kill [-u: string@procs.user, pid: int]";
    assert!(errors(source).is_empty());
}

/// A provider's required parameters must be bound by the declarations that use it; optional
/// ones (flags, `name?`, rests) may stay unbound.
#[test]
fn required_provider_parameters_must_be_bound() {
    let provider =
        "def clusters [workspace: string, file?: path, --profile: string, ...more] { [] }\n";
    let errors_of = |body: &str| errors(&format!("{provider}{body}"));
    let reported = errors_of(
        "extern databricks [--profile(-p): string]
        extern \"databricks clusters start\" [id: string@clusters.id]",
    );
    assert!(
        matches!(reported.as_slice(), [ParseError::UnboundProviderParameter { param, .. }] if param == "workspace"),
        "{reported:#?}"
    );
    assert!(
        errors_of(
            "extern databricks [--workspace(-w): string]
        extern \"databricks clusters start\" [id: string@clusters.id]",
        )
        .is_empty()
    );
}

#[test]
fn sequences_are_checked() {
    assert!(has_error(
        &errors("type t = [text text]"),
        "nu::parser::adjacent_text"
    ));
    let reported = errors("extern x [y: [text text]]");
    assert!(
        matches!(reported.as_slice(), [ParseError::AdjacentText(_)]),
        "reported once: {reported:#?}"
    );
    assert!(has_error(
        &errors(r#"type sed = ["s" delim: string $delm]"#),
        "nu::parser::invalid_sequence"
    ));
    assert!(has_error(
        &errors("extern x [...c: string@(remote nowhere)]"),
        "nu::parser::invalid_sequence"
    ));
    assert!(has_error(
        &errors("extern x [y: string@(nope)]"),
        "nu::parser::invalid_sequence"
    ));
    assert!(!errors("extern x [y: nope]").is_empty());
}

#[test]
fn a_type_with_a_source_lends_it_to_def_parameters() {
    let engine_state = parse_ok("type color = string@[red green]\ndef paint [c: color] {}");
    let paint = signature(&engine_state, "paint");
    assert_eq!(paint.required_positional[0].shape, SyntaxShape::String);
    assert!(matches!(
        paint.required_positional[0].completion,
        Some(Completion::List(_))
    ));
}

#[test]
fn def_rejects_the_completion_language() {
    for source in [
        "def f [--[no-]track] {}",
        "def f [-I*: string] {}",
        "def f [-I<dir>: string] {}",
        "def f [--color[=]: string] {}",
        "def f [-exec] {}",
        "def f [(--a | --b)?] {}",
        "def f [x: [a b]] {}",
        "def f [--files: ...path] {}",
        "def f [x: string@git-refs.name] {}",
    ] {
        assert!(
            has_error(&errors(source), "nu::parser::extern_only_syntax"),
            "{source}: {:#?}",
            errors(source)
        );
    }
}

#[test]
fn extern_strict_accepts_completion_language_spellings() {
    assert!(errors("extern --strict tool [-exec: string@(command --until [';']), --[no-]color, -I<dir>: directory, /MIR, +x]").is_empty());
    assert!(errors("extern --strict tool [--verbose(-v), -n: int]").is_empty());
}

#[test]
fn an_ordinary_type_alias_keeps_its_order() {
    // Only types written in the completion language are declared ahead.
    assert!(has_error(
        &errors("def f [x: Size] {}; type Size = filesize"),
        "nu::parser::type_alias_used_before_definition"
    ));
}

/// The spans of a flag's parts and markers never overlap, so each can be highlighted.
#[test]
fn spelling_parts_and_markers_are_disjoint() {
    let engine_state =
        parse_ok("extern tool [--[no-]track(-t), --color[=]: string, -I*: directory]");
    let tool_body = body(&engine_state, "tool");
    let mut texts = vec![];
    for element in tool_body {
        let flag = flag(element);
        let mut spans: Vec<Span> = flag
            .spelling
            .iter()
            .map(|part| match part {
                SpellingPart::Text(part) => part.span,
                SpellingPart::Hole(hole) => hole.name.as_ref().expect("named").span,
            })
            .collect();
        spans.extend(flag.negatable);
        spans.extend(flag.optional_attached);
        spans.extend(flag.repeatable);
        spans.extend(flag.short.as_ref().map(|short| short.span));
        spans.sort_by_key(|span| span.start);
        for pair in spans.windows(2) {
            assert!(
                pair[0].end <= pair[1].start,
                "{} overlaps: {spans:?}",
                flag.text()
            );
        }
        texts.push(
            flag.spelling
                .iter()
                .map(|part| match part {
                    SpellingPart::Text(part) => text(&engine_state, part.span),
                    SpellingPart::Hole(hole) => {
                        text(&engine_state, hole.name.as_ref().expect("named").span)
                    }
                })
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(texts, [vec!["--", "track"], vec!["--color"], vec!["-I"]]);
    assert_eq!(flag(&tool_body[0]).leading_text(), "--track");
}

/// `<name>` without a type is the glued value; `<name: TYPE>` is part of the name, and the
/// value after `:` is the next word.
#[test]
fn a_spelling_hole_is_the_value_unless_it_has_a_type() {
    let engine_state = parse_ok(
        r#"
        def codecs [--stream: string]: nothing -> table<codec: string, stream: string> { [] }
        extern ffmpeg [
            -I<dir>: directory
            "-c:<stream: string@[v a s d]>"*: string@codecs.codec
        ]
        "#,
    );
    let body = body(&engine_state, "ffmpeg");

    let include = flag(&body[0]);
    assert_eq!(include.value, FlagValue::Glued { hole: 1 });
    let dir = include.value_hole().expect("the value's hole");
    assert_eq!(dir.shape, SyntaxShape::Directory);
    assert_eq!(text(&engine_state, dir.shape_span), "directory");

    let codec = flag(&body[1]);
    assert!(codec.repeatable.is_some());
    assert!(codec.value_hole().is_none());
    let SpellingPart::Hole(stream) = &codec.spelling[1] else {
        panic!("expected a hole");
    };
    assert_eq!(text(&engine_state, stream.shape_span), "string");
    assert!(matches!(
        stream.shape.completion().map(|c| &c.item),
        Some(Completion::List(_))
    ));
    let FlagValue::Value(value) = &codec.value else {
        panic!("expected a next-word value, got {:?}", codec.value);
    };
    assert_eq!(value.item.table_column(), Some("codec"));
    // (`parse_ok`: `stream` in the spelling binds the provider's `--stream`.)

    let reported = errors("extern x [-I<dir>]");
    assert!(
        has_error(&reported, "nu::parser::invalid_sequence"),
        "{reported:#?}"
    );
    let reported = errors("extern x [-I<a><b>: string]");
    assert!(
        has_error(&reported, "nu::parser::invalid_sequence"),
        "{reported:#?}"
    );
    let reported = errors(
        "def codecs []: nothing -> table<codec: string, stream: int> { [] }
        extern ffmpeg [\"-c:<stream: string>\": string@codecs.codec]",
    );
    assert!(
        has_error(&reported, "nu::parser::join_type_mismatch"),
        "a spelling hole joins: {reported:#?}"
    );
}

/// A type naming a sequence is a sequence type, and `list<…>` keeps its shape for a `def`.
#[test]
fn list_and_record_types_keep_their_shape_for_def() {
    let engine_state = parse_ok(
        r#"
        type ssh-target = [(user: string "@")? host: string]
        type hops = list<ssh-target>
        type my_hosts = list<string@hosts>
        type quoted = record<"a@b": int, "c|d": string, text: string>
        def jump [h: hops, m: my_hosts, q: quoted] {}
        extern ssh [-J: hops, -H: my_hosts]
        "#,
    );
    let SyntaxShape::List(inner) = alias_shape(&engine_state, "hops") else {
        panic!("expected list<ssh-target>");
    };
    assert_eq!(alias_name(&engine_state, &inner), "ssh-target");
    assert!(alias_shape(&engine_state, "my_hosts").has_completion_syntax());
    let quoted = engine_state
        .find_type_alias(b"quoted", &[])
        .map(|id| engine_state.get_type_alias(id))
        .expect("quoted");
    assert!(
        !quoted.shape.has_completion_syntax(),
        "`@` and `|` in quotes don't count"
    );

    let jump = signature(&engine_state, "jump");
    let shapes: Vec<_> = jump
        .required_positional
        .iter()
        .map(|p| p.shape.clone())
        .collect();
    assert_eq!(shapes[0], SyntaxShape::List(Box::new(SyntaxShape::String)));
    assert_eq!(shapes[1], SyntaxShape::List(Box::new(SyntaxShape::String)));
    assert!(matches!(shapes[2], SyntaxShape::Record(_)));

    // In an extern's word they are `a,b`: one string.
    let ssh = signature(&engine_state, "ssh");
    assert!(
        ssh.named
            .iter()
            .all(|flag| flag.arg == Some(SyntaxShape::String))
    );
}

/// Provider parameters bound by a short flag, by the engine, or by an earlier reading of a
/// parent; a path as an extern's name; a section of a flag of an earlier reading.
#[test]
fn no_false_diagnostics_for_bound_parameters_and_routes() {
    let engine_state = parse_ok(
        r#"
        def tmux-panes [-L: string, token: string, --place: string, buffer?: string] { [] }
        extern tmux [-L: string]
        extern "tmux select-pane" [-t: string@tmux-panes.pane]

        def chains [--table: string] { [] }
        extern iptables [--table(-t): string]
        extern iptables [--match(-m)*: string]
        extern "iptables -m state" [--state: string@chains.state]

        extern "/usr/bin/foo" [--x]
        "#,
    );
    let foo = extern_decl(&engine_state, "/usr/bin/foo");
    assert!(matches!(&foo.route[0], RoutePart::Word(word) if word.item == "/usr/bin/foo"));

    let reported = errors(
        "def tmux-panes [socket: string] { [] }
        extern tmux []
        extern \"tmux select-pane\" [-t: string@tmux-panes.pane]",
    );
    assert!(
        matches!(reported.as_slice(), [ParseError::UnboundProviderParameter { param, .. }] if param == "socket"),
        "{reported:#?}"
    );
}

/// Commands defined further down the same block can be named: `list<ld>`, `(argv-of ld)`,
/// `@expand`, `@provider.column`, `@completer`.
#[test]
fn sources_and_commands_may_be_defined_later() {
    let source = r#"
        @expand git-aliases
        extern git []
        extern cc ["-Wl,<args>": list<ld>, -X: string@(argv-of ld), -r: string@git-refs.name, -c: string@complete-me]
        extern ld [...args: string]
        def git-aliases [] { [] }
        def git-refs [] { [] }
        def complete-me [] { [] }
    "#;
    let engine_state = parse_ok(source);
    let cc_body = body(&engine_state, "cc");
    let wl = flag(&cc_body[0]);
    let SyntaxShape::List(inner) = &wl.value_hole().expect("glued").shape else {
        panic!("expected list<ld>");
    };
    assert_eq!(**inner, SyntaxShape::ExternArgv("ld".into()));
    assert!(extern_decl(&engine_state, "git").expand.is_some());
    let FlagValue::Value(provider) = &flag(&cc_body[2]).value else {
        panic!("expected a value");
    };
    assert!(matches!(
        provider.item.completion().map(|c| &c.item),
        Some(Completion::Table(_))
    ));

    // The same in a module, with its exports.
    let module = format!(
        "module m {{ {} }}",
        source
            .replace("extern ", "export extern ")
            .replace("def ", "export def ")
    );
    let reported = errors(&module);
    assert!(reported.is_empty(), "in a module: {reported:#?}");
}

/// Positionals after a literal `--` are their own run, so a required one may follow an
/// optional one before the `--`.
#[test]
fn positionals_after_the_terminator_are_optional_for_nushell() {
    let engine_state = parse_ok("extern \"git checkout\" [branch?: string, --, target: path]");
    let checkout = signature(&engine_state, "git checkout");
    let optional: Vec<_> = checkout
        .optional_positional
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(optional, ["branch", "target"]);
    assert!(checkout.required_positional.is_empty());
    let body = body(&engine_state, "git checkout");
    assert!(matches!(body[1].kind, ElementKind::Terminator));
    assert!(!hole(&body[2]).optional, "the body keeps `target` required");
}

/// A section may be scoped to a type, and a type may name a sequence type, declared further
/// down the block: the predeclared type is already a sequence.
#[test]
fn types_declared_below_are_sequences_already() {
    let engine_state = parse_ok(
        r#"
        extern "ff-output -f mp4" [-movflags: string]
        type hops = list<ssh-target>
        type ff-output = [(-f: string)* out: string]
        type ssh-target = [(user: string "@")? host: string]
        "#,
    );
    let section = extern_decl(&engine_state, "ff-output -f mp4");
    let RoutePart::Type(scope) = &section.route[0] else {
        panic!("expected a type-scoped section: {:?}", section.route);
    };
    assert_eq!(engine_state.get_type_alias(scope.item).name, "ff-output");
    let SyntaxShape::List(inner) = alias_shape(&engine_state, "hops") else {
        panic!(
            "expected a list, got {:?}",
            alias_shape(&engine_state, "hops")
        );
    };
    assert_eq!(alias_name(&engine_state, &inner), "ssh-target");
}

/// A line being written ends inside brackets: they are reported unclosed, and what they hold is
/// read to the end of the text, its last character included.
#[test]
fn unclosed_brackets_are_read_to_the_end() {
    let providers = "def git-refs []: nothing -> table<name: string, kind: string> { [] }\n";
    for unfinished in [
        "extern tool [-J: list<ld",
        "extern tool [x: string@git-refs.name(kind: b",
        "extern tool [x: string@(command --until [\";\"",
        "extern tool [x: string@(labels streams",
        "type t = [r: record<a: int, b: s",
        "extern \"tool <x: string@git-refs.name\" []",
    ] {
        let errors = errors(&format!("{providers}{unfinished}"));
        assert!(!errors.is_empty(), "{unfinished}");
    }
    let (engine_state, errors) = parse_source(&format!(
        "{providers}extern tool [x: string@git-refs.name(kind: b"
    ));
    assert!(
        has_error(&errors, "nu::parser::unclosed_delimiter"),
        "{errors:#?}"
    );
    let Some(Completion::Table(table)) = hole(&body(&engine_state, "tool")[0])
        .shape
        .completion()
        .map(|c| &c.item)
    else {
        panic!("expected a table source");
    };
    assert_eq!(table.fixed[0].value.item, "b");
}

/// A bare `@provider` in an extern written in the completion language, and a provider inside a
/// type the extern names, must have every required parameter bound; a classic extern's `@completer` is
/// handed the line instead.
#[test]
fn bare_providers_and_providers_in_types_are_bound() {
    let unbound =
        |source: &str| has_error(&errors(source), "nu::parser::unbound_provider_parameter");
    let providers = "
        def comp [context: string] { [] }
        def panes [socket: string] { [] }
        type target = [session: string@panes.session]
    ";
    // Legacy `[context: string]` custom completers are allowed on any extern.
    assert!(!unbound(&format!(
        "{providers} extern tool [--mode: string@comp, -v*]"
    )));
    assert!(!unbound(&format!(
        "{providers} extern plain [--mode: string@comp]"
    )));
    // Non-legacy provider parameters must be bound on any extern.
    assert!(unbound(&format!(
        "{providers} extern tool [--mode: string@panes, -v*]"
    )));
    assert!(unbound(&format!("{providers} extern tmux [-t: target]")));
    assert!(!unbound(&format!(
        "{providers} extern tmux [--socket(-L): string, -t: target]"
    )));
}

/// A rest parameter (`...files: path`) is allowed inside a `(...)` group of an `extern` body,
/// while bracketed `[...]` sequences still reject it.
#[test]
fn rest_parameter_is_allowed_inside_extern_group() {
    let engine_state = parse_ok("extern mi [prog: path (-a | ...files: path)]");
    let elements = body(&engine_state, "mi");
    let ElementKind::Group(group) = &elements[1].kind else {
        panic!("expected a group element");
    };
    let rest_hole = hole(&group.body.branches[1].elements[0]);
    assert!(rest_hole.rest);
    assert_eq!(
        rest_hole.name.as_ref().map(|n| n.item.as_str()),
        Some("files")
    );

    assert!(has_error(
        &errors("type seq = [(...files: path)]"),
        "nu::parser::invalid_sequence"
    ));
    assert!(has_error(
        &errors("extern tool [arg: [...files: path]]"),
        "nu::parser::invalid_sequence"
    ));
}
