use super::*;
use nu_parser::{FlatShape, flatten_block, flatten_block_with_externs};
use nu_protocol::{
    Completion, Delegation, ElementKind, FlagSpec, FlagValue, GlobalFlags, RefreshPolicy, RuleKind,
};
use std::time::Duration;

fn extern_decl<'a>(es: &'a EngineState, name: &str) -> &'a ExternDecl {
    decl(es, name).as_extern().expect("extern")
}

/// The flags an extern of `parameters` declares.
fn flags(parameters: &str) -> Vec<FlagSpec> {
    let es = parse_ok(&format!("extern tool [{parameters}]"));
    let elements = extern_decl(&es, "tool").readings[0].elements.iter();
    let flags = elements.filter_map(|element| match &element.kind {
        ElementKind::Flag(flag) => Some((**flag).clone()),
        _ => None,
    });
    flags.collect()
}

/// The signature `name` has, written `a, b?: int, ...c, --long(-s): string`.
fn signature(es: &EngineState, name: &str) -> String {
    let signature = decl(es, name).signature();
    let required = signature
        .required_positional
        .iter()
        .map(|arg| ("", "", arg));
    let optional = signature
        .optional_positional
        .iter()
        .map(|arg| ("", "?", arg));
    let rest = signature.rest_positional.iter().map(|arg| ("...", "", arg));
    let positionals = required
        .chain(optional)
        .chain(rest)
        .map(|(before, after, arg)| format!("{before}{}{after}: {}", arg.name, arg.shape));
    let flags = signature
        .named
        .iter()
        .filter(|flag| flag.long != "help")
        .map(|flag| {
            let long = (!flag.long.is_empty()).then(|| format!("--{}", flag.long));
            let short = flag.short.map(|short| match long {
                Some(_) => format!("(-{short})"),
                None => format!("-{short}"),
            });
            let value = flag.arg.as_ref().map(|shape| format!(": {shape}"));
            [long, short, value].into_iter().flatten().collect()
        });
    positionals.chain(flags).collect::<Vec<String>>().join(", ")
}

#[test]
fn an_extern_has_the_signature_its_parameters_describe() {
    for (parameters, expected) in [
        (
            "--jobs(-j): int, --verbose, -Z: string@[a b], name?: string, ...rest: int",
            "name?: string, ...rest: int, --jobs(-j): int, --verbose, -Z: string",
        ),
        (
            "destination: target, -J: list<target>, -v*",
            "destination: string, ...args: external-argument, -J: string, -v",
        ),
        (
            "--[no-]track(-t), --color[=]: string, -I*: directory",
            "...args: external-argument, --track(-t), --no-track, --color: string, -I: directory",
        ),
        (
            "--files: ...path, --arg*: (name: string, value: string)",
            "...args: external-argument",
        ),
        (
            "-L<dir>: directory, -std=: string, +<toolchain>: string, /MIR, -exec",
            "...args: external-argument",
        ),
        (
            "--font-size=: int, --quiet",
            "...args: external-argument, --font-size: int, --quiet",
        ),
        (
            "source: path, --, target: path",
            "source: path, target?: path, ...args: external-argument",
        ),
        (
            "prog: path (-a | ...files: path)",
            "prog: path, ...files: path, -a",
        ),
        (
            "...shared, arg: string",
            "arg: string, ...args: external-argument, --fast(-f), --json",
        ),
        (
            "...left, ...right, --own(-o)",
            "...args: external-argument, --fast(-f), --json, --left(-l), --right(-r), --own(-o)",
        ),
        (
            "...forward",
            "...args: external-argument, --fast(-f), --json",
        ),
    ] {
        let es = parse_ok(&format!(
            "extern tool [{parameters}]
             type target = [(user: string \"@\")? host: string]
             type shared = (--fast(-f), --json)
             type left = (...shared, --left(-l))
             type right = (...shared, --right(-r))
             type forward = shared"
        ));
        assert_eq!(signature(&es, "tool"), expected, "{parameters}");
    }
}

#[test]
fn a_strict_extern_s_signature_takes_only_what_it_names() {
    let es = parse_ok("extern loose [--a]; extern --strict tight [--a]");
    assert_eq!(signature(&es, "loose"), "...args: external-argument, --a");
    assert_eq!(signature(&es, "tight"), "--a");
}

#[test]
fn a_flag_is_spelled_as_it_is_written() {
    for (written, spellings) in [
        ("--[no-]track(-t)", "--track --no-track -t"),
        ("--color[=]: string", "--color"),
        ("-L<dir>: directory", "-L"),
        ("-std=: string", "-std="),
        (r#""-c:<stream: string@[v a]>": string"#, "-c:"),
        ("+<toolchain>: string", "+"),
        ("/MIR", "/MIR"),
        ("-exec", "-exec"),
        ("--limit(-l --lim): int", "--limit -l --lim"),
    ] {
        assert_eq!(
            flags(written)[0].spellings().join(" "),
            spellings,
            "{written}"
        );
    }
}

#[test]
fn a_delegation_says_what_reads_the_words() {
    for (source, expected) in [
        ("command", "command until [] repeat false"),
        ("(command --repeat)", "command until [] repeat true"),
        (
            r#"(command --until [";" "+"])"#,
            r#"command until [";", "+"] repeat false"#,
        ),
        ("(argv-of ld)", "ld split None"),
        (r#"(argv-of ld --split ",")"#, r#"ld split Some(",")"#),
        ("(script sh)", "script sh"),
    ] {
        let flags = flags(&format!("-x: string@{source}"));
        let FlagValue::Value(shape) = &flags[0].value else {
            panic!("`{source}` is no value: {flags:?}");
        };
        let Some(Completion::Delegation(delegation)) = shape.item.completion().map(|c| &c.item)
        else {
            panic!("`{source}` delegates nothing: {shape:?}");
        };
        let described = match delegation {
            Delegation::Command { until, repeat, .. } => {
                format!("command until {until:?} repeat {repeat}")
            }
            Delegation::ArgvOf { command, split } => format!("{} split {split:?}", command.item),
            Delegation::Script { shell } => format!("script {}", shell.item),
            other => format!("{other:?}"),
        };
        assert_eq!(described, expected, "{source}");
    }
}

#[test]
fn a_type_may_be_declared_after_its_use() {
    let es = parse_ok(
        "type spread = (...fwd-flags)
         extern fwd [...spread, arg: fwd-target]
         const unscoped = (1 + 1)
         (2 + 2)
         type fwd-flags = (--fast(-f))
         type fwd-target = [host: string]
         type color = string@[red green]",
    );
    assert_eq!(
        signature(&es, "fwd"),
        "arg: string, ...args: external-argument, --fast(-f)"
    );
    rejected(
        "type_alias_used_before_definition",
        &["def f [x: Size] {}; type Size = filesize"],
    );
}

#[test]
fn declarations_of_one_name_are_its_readings_and_sections() {
    let es = parse_ok(
        "export extern ps [-f]
         export extern ps [-g]
         do { extern ps [-h] }
         extern iptables [--match(-m)*: string]
         extern 'iptables -m state' [--state: string]
         extern mytool [--foo]
         extern 'mytool sub' [--bar]
         hide mytool",
    );
    assert_eq!(extern_decl(&es, "ps").readings.len(), 2);
    assert!(extern_decl(&es, "iptables -m state").is_section());
    let ws = StateWorkingSet::new(&es);
    let family: Vec<&[u8]> = ws
        .extern_family(b"mytool")
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(family, [b"mytool sub"]);
}

#[test]
fn attributes_describe_the_reading_they_precede() {
    let es = parse_ok(
        "@global [-n --context]
         @requires [--follow] [--since]
         @at-most-one [--follow --plain]
         @prefix
         @no-terminator
         @bundle
         extern kube [--namespace(-n): string, --context: string, --follow, --since: string, --plain]",
    );
    let reading = &extern_decl(&es, "kube").readings[0];
    assert!(reading.prefix && reading.no_terminator && reading.bundle);
    assert!(matches!(&reading.global, GlobalFlags::Flags(flags) if flags.len() == 2));
    let kinds: Vec<RuleKind> = reading.rules.iter().map(|rule| rule.kind).collect();
    assert_eq!(kinds, [RuleKind::Requires, RuleKind::AtMostOne]);
}

#[test]
fn refresh_says_when_a_provider_runs_again() {
    let watch = |paths: &[&str], ttl| RefreshPolicy::Watch {
        paths: paths.iter().map(Into::into).collect(),
        ttl,
    };
    for (attribute, expected) in [
        ("once", RefreshPolicy::Once),
        ("live", RefreshPolicy::Live),
        ("30sec", RefreshPolicy::Ttl(Duration::from_secs(30))),
        ("--watch [.git/HEAD]", watch(&[".git/HEAD"], None)),
        (
            "2min --watch [a b]",
            watch(&["a", "b"], Some(Duration::from_secs(120))),
        ),
    ] {
        let es = parse_ok(&format!("@refresh {attribute}\ndef p [] {{ [] }}"));
        assert_eq!(
            decl(&es, "p").refresh_policy(),
            Some(&expected),
            "{attribute}"
        );
    }
}

/// A `|` between types makes one type that is either, in a `def` as in an extern; a closure's
/// parameters still end at theirs.
#[test]
fn a_def_reads_types_as_an_extern_does() {
    let es = parse_ok(
        "def baz [] { [] }
         type color = string@[red green]
         type hops = list<[host: string]>
         def foo [bar: int | string@baz, c: color, h: hops, ...more: int | bool] {}
         let f = {|x: int, y: string| $x }",
    );
    assert_eq!(
        signature(&es, "foo"),
        "bar: oneof<int, string>, c: string, h: list<string>, ...more: oneof<int, bool>"
    );
    let signature = decl(&es, "foo").signature();
    let sources = signature
        .required_positional
        .iter()
        .map(|arg| arg.completion.is_some());
    assert_eq!(sources.collect::<Vec<_>>(), [true, true, false]);
}

/// A comment after a blank line heads what follows it, and describes nothing before it.
#[test]
fn a_comment_after_a_blank_line_describes_nothing_before_it() {
    let es = parse_ok(
        "extern foo [
            --a  # Flag a
            # more about a

            # Output options
            --b  # Flag b
        ]",
    );
    let elements = extern_decl(&es, "foo").readings[0].elements.iter();
    let descriptions: Vec<&str> = elements.map(|e| e.description.as_str()).collect();
    assert_eq!(descriptions, ["Flag a\nmore about a", "Flag b"]);
}

#[test]
fn a_mistaken_declaration_is_reported_as_what_it_is() {
    for (code, sources) in [
        (
            "route_flag_not_declared",
            &["extern a [--t: string]; extern \"a -m x\" [--s]"][..],
        ),
        (
            "unknown_source_column",
            &[
                "def r []: nothing -> table<a: string> { [] }; extern g [x: string@r.b]",
                "const t = [[a]; [1]]; extern g [x: string@$t.b]",
            ],
        ),
        (
            "join_type_mismatch",
            &[
                "def p []: nothing -> table<pid: int, u: string> { [] }; \
                 extern k [-u: string@p.u, pid: string]",
                "def c []: nothing -> table<c: string, s: int> { [] }; \
                 extern f [\"-c:<s: string>\": string@c.c]",
            ],
        ),
        (
            "unbound_provider_parameter",
            &[
                "def cl [ws: string] { [] }; extern d [id: string@cl.id]",
                "def p [sock: string] { [] }; type t = [s: string@p.s]; extern tm [-t: t]",
            ],
        ),
        (
            "adjacent_parts",
            &[
                "type t = [text text]",
                "extern x [y: [text text]]",
                "type a = [text]; extern x [y: [...a ...a]]",
                r#"extern x [y: [text (":")? text]]"#,
            ],
        ),
        (
            "invalid_sequence",
            &[
                r#"type sed = ["s" delim: string $delm]"#,
                r#"extern sed [script: ["s" d: string text $d]]"#,
                "extern x [...c: string@(remote nowhere)]",
                "extern x [y: string@(nope)]",
                "extern x [-I<dir>]",
                "extern x [-I<a><b>: string]",
                "extern tool [arg: [(...files: path)]]",
                "extern tool [arg: [...files: path]]",
            ],
        ),
        (
            "extern_only_syntax",
            &[
                "def f [--[no-]track] {}",
                "def f [-I*: string] {}",
                "def f [-I<dir>: string] {}",
                "def f [--color[=]: string] {}",
                "def f [-exec] {}",
                "def f [(--a | --b)?] {}",
                "def f [x: [a b]] {}",
                "def f [--files: ...path] {}",
                "def f [--bin?: string] {}",
                "def f [x: string@r.n] {}",
            ],
        ),
        (
            "unclosed_delimiter",
            &["extern tool [x: string@(argv-of streams"],
        ),
        (
            "No flag `--missing` in this extern",
            &[
                "@global [--missing]\nextern tool [--ok]",
                "@requires [--missing] [--ok]\nextern tool [--ok]",
                "@requires [--ok] [--missing]\nextern tool [--ok]",
            ],
        ),
        (
            "`@prefix` only applies to `extern`",
            &["@prefix\ndef tool [] {}"],
        ),
        (
            "Invalid `@refresh`",
            &[
                "@refresh live --watch [a]\ndef p [] { [] }",
                "@refresh soon\ndef p [] { [] }",
            ],
        ),
        (
            "`@refresh` only applies to a `def`",
            &["@refresh once\nextern tool []"],
        ),
        (
            "invalid_sequence",
            &[
                // A route.
                "extern \"moar(moor)\" []",
                "extern git []; extern \"git checkout(co) -b\" [--force]",
                "extern git []; extern \"git checkout <branch: string>\" [--force]",
                "extern git []; extern \"git checkout --\" [...paths: path]",
                // Where a source may be written.
                "extern qemu [-netdev: string@(labels netdevs --declare)]",
                "def src [] { [] }; type opts = (--a); extern cmd [...opts@src]",
                "def src [] { [] }; extern cmd [(--a | --b)@src]",
                "def src [] { [] }; extern cmd [[--a]@src]",
                "def src [] { [] }; extern cmd [arg@src]",
                "def src [] { [] }; extern cmd [--flag@src]",
                // A type that is itself.
                "type a = [...a]",
                "type a = [...b]; type b = [...a]",
                "type a = [...b]; type b = [...c]; type c = [...a]",
                "type a = [([...b])?]; type b = ((--x | ...a))",
                "type a = b; type b = [...a]",
                "type a = [...b]; type b = [...a]; extern cyc [...a]",
            ],
        ),
    ] {
        rejected(code, sources);
    }
}

/// The parts `source` is highlighted as.
fn shapes(source: &str) -> Vec<(String, FlatShape)> {
    let es = nu_cmd_lang::create_default_context();
    let mut ws = StateWorkingSet::new(&es);
    let block = parse(&mut ws, None, source.as_bytes(), false);
    let text = |span| String::from_utf8_lossy(ws.get_span_contents(span)).into_owned();
    let shapes = flatten_block(&ws, &block).into_iter();
    shapes.map(|(span, shape)| (text(span), shape)).collect()
}

#[test]
fn each_part_of_a_declaration_is_highlighted_as_what_it_is() {
    let source = r##"
        const modes = [[name]; [fast]]
        def refs []: nothing -> table<name: string> { [] }
        type target = [(user: string "@")? host: string (":" port: int)?]
        type format = [(text | "#{" text "}")*]
        type shared = (--verbose(-v))
        @at-most-one [--oneline --format]
        @expand refs
        extern "iptables -m state" [
            ...shared, --[no-]track(-t), --color[=]: string, --mode: string@$modes.name,
            --oneline, --format: string@refs.name,
            ...args: string@(command --until ["]" ";"] --repeat)
        ]
        def f [x: int, --y: string] {}
        "##;
    let shapes = shapes(source);
    let mut rest = shapes.iter();
    for (text, shape) in [
        ("\"@\"", FlatShape::String),
        ("?", FlatShape::Operator),
        ("|", FlatShape::Pipe),
        ("\"}\"", FlatShape::String),
        ("--oneline", FlatShape::Flag),
        ("refs", FlatShape::InternalCall(DeclId::new(0))),
        ("-m", FlatShape::Flag),
        ("...", FlatShape::Operator),
        ("shared", FlatShape::Keyword),
        ("[no-]", FlatShape::Operator),
        ("[=]", FlatShape::Operator),
        ("command", FlatShape::Keyword),
        ("--until", FlatShape::Flag),
        ("\"]\"", FlatShape::String),
        ("--repeat", FlatShape::Flag),
        ("[x: int, --y: string]", FlatShape::Signature),
    ] {
        let is_shape = |known: &FlatShape| known.as_str() == shape.as_str();
        assert!(
            rest.any(|(known, as_what)| known == text && is_shape(as_what)),
            "no `{text}` as {shape:?} in {shapes:#?}"
        );
    }
}

/// However a declaration or a call is cut short, its highlighting is of whole characters, in order.
#[test]
fn highlighting_covers_each_character_once_at_any_cut() {
    const SOURCE: &str = "def hosts [] { [] }\n\
        type общ = (--тихо(-т), --host: string@hosts)\n\
        export extern \"ут в\" [...общ, ц?: string@[р 🦀], --[no-]x*, -I<d>: path]\n\
        ут в -т --host prod 🦀 -Iй";
    let es = nu_cmd_lang::create_default_context();
    for (end, _) in SOURCE.char_indices().chain([(SOURCE.len(), ' ')]) {
        let source = &SOURCE[..end];
        let mut ws = StateWorkingSet::new(&es);
        // The spans of a file that isn't the first start past zero.
        let _ = ws.add_file("before.nu", b"# offset\n");
        let base = ws.next_span_start();
        let block = parse(&mut ws, None, source.as_bytes(), false);
        let rich = flatten_block_with_externs(&ws, &block);
        for shapes in [&rich.shapes, &rich.extern_shapes] {
            let mut from = 0;
            for (span, _) in shapes {
                let part = source.get(span.start - base..span.end - base);
                assert!(
                    span.start - base >= from && part.is_some_and(|part| !part.is_empty()),
                    "{span:?} after {from} in `{source}`"
                );
                from = span.end - base;
            }
        }
        assert!(end < SOURCE.len() || !rich.extern_shapes.is_empty());
    }
}

/// Everything a call takes to read is counted together, wherever in it a grammar is read, and by
/// the work done rather than by a clock. A call that takes too much is neither painted nor
/// reported, since what is made of half of one says nothing of it.
#[test]
fn a_call_that_takes_too_long_to_read_is_left_alone() {
    // Each with whether `--unknown` is a word of what it takes.
    let cases = [
        ("-F: format", false),
        (r#""-F<of: format>""#, false),
        ("-F: [of: format, and: int]", false),
        ("...words: [(of: format)*]", true),
    ];
    for (parameters, known) in cases {
        let shelf = Shelf::of(&format!(
            r##"type format = [(text | "#{{" format "}}")*]; extern --strict tmux [{parameters}]"##
        ));
        let read = |opened: usize| {
            let glued = if parameters.starts_with('"') { "" } else { " " };
            let line = format!("--unknown -F{glued}{}", "#{".repeat(opened));
            let mut atoms = vec![Atom::bare("tmux", 0..4)];
            for word in line.split(' ') {
                let start = atoms.last().map_or(0, |atom| atom.span.end + 1);
                atoms.push(Atom::bare(word, start..start + word.len()));
            }
            let painted = nu_completion::highlight(&shelf, &atoms).is_some();
            (painted, nu_completion::check(&shelf, &atoms).is_empty())
        };
        assert_eq!(read(10), (true, known), "{parameters}");
        assert_eq!(read(2_000), (false, true), "{parameters}");
    }
}
