//! Highlighting the completion language: the flattened parts of `extern` names and bodies, of
//! `type` right-hand sides and of the extern attributes.

use nu_parser::{flatten_block, parse};
use nu_protocol::{Span, engine::StateWorkingSet};

/// The parts `source` flattens to, as their text and shape name (without `shape_`), after
/// checking that they are sorted, do not overlap and are not empty.
fn shapes(source: &str) -> Vec<(String, String)> {
    let engine_state = nu_cmd_lang::create_default_context();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let block = parse(&mut working_set, None, source.as_bytes(), false);
    assert!(
        working_set.parse_errors.is_empty(),
        "{:#?}",
        working_set.parse_errors
    );
    let flattened = flatten_block(&working_set, &block);
    let mut end = 0;
    for (span, shape) in &flattened {
        assert!(
            span.start >= end && span.start < span.end,
            "{shape} at {span:?} overlaps or is empty: {flattened:#?}"
        );
        end = span.end;
    }
    let text =
        |span: Span| String::from_utf8_lossy(working_set.get_span_contents(span)).into_owned();
    flattened
        .into_iter()
        .map(|(span, shape)| {
            let name = shape.as_str().trim_start_matches("shape_").to_owned();
            (text(span), name)
        })
        .collect()
}

/// `expected` as owned pairs.
fn parts(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    (expected.iter())
        .map(|(text, shape)| ((*text).to_owned(), (*shape).to_owned()))
        .collect()
}

/// Assert that `shapes` has each of `expected`, in order.
#[track_caller]
fn assert_has(shapes: &[(String, String)], expected: &[(&str, &str)]) {
    let mut rest = shapes.iter();
    for (text, shape) in expected {
        assert!(
            rest.any(|(t, s)| t == text && s == shape),
            "no `{text}` as {shape} (in order) in {shapes:#?}"
        );
    }
}

#[test]
fn an_extern_body_is_cut_into_flags_markers_sources_and_signature() {
    let source = r#"extern tool [--[no-]track(-t), -o*: record<Compression: bool>, "-c:<stream: string@[v a]>": string, -I<dir>: directory, --color[=]: string, host: string@hosts, ...command: string@(remote host)]"#;
    assert_eq!(
        shapes(source),
        parts(&[
            ("extern", "internalcall"),
            ("tool", "string"),
            ("[", "signature"),
            ("--", "flag"),
            ("[no-]", "operator"),
            ("track", "flag"),
            ("(", "signature"),
            ("-t", "flag"),
            ("), ", "signature"),
            ("-o", "flag"),
            ("*", "operator"),
            (": record<Compression: bool>, ", "signature"),
            ("\"", "flag"),
            ("-c:", "flag"),
            ("<stream: string", "signature"),
            ("@", "operator"),
            ("[", "list"),
            ("v", "string"),
            (" ", "signature"),
            ("a", "string"),
            ("]", "list"),
            (">", "signature"),
            ("\"", "flag"),
            (": string, ", "signature"),
            ("-I", "flag"),
            ("<dir>: directory, ", "signature"),
            ("--color", "flag"),
            ("[=]", "operator"),
            (": string, host: string", "signature"),
            ("@", "operator"),
            ("hosts", "keyword"),
            (", ...command: string", "signature"),
            ("@", "operator"),
            ("(", "signature"),
            ("remote", "keyword"),
            (" ", "signature"),
            ("host", "string"),
            (")]", "signature"),
        ])
    );
}

#[test]
fn a_type_sequence_is_cut_into_literals_groups_and_holes() {
    // ssh's destination.
    let source = r#"type ssh-target = [(user: string "@")? host: string (":" port: int)?]"#;
    assert_eq!(
        shapes(source),
        parts(&[
            ("type", "internalcall"),
            ("ssh-target", "string"),
            ("=", "keyword"),
            ("[(user: string ", "signature"),
            ("\"@\"", "string"),
            (")", "signature"),
            ("?", "operator"),
            (" host: string (", "signature"),
            ("\":\"", "string"),
            (" port: int)", "signature"),
            ("?", "operator"),
            ("]", "signature"),
        ])
    );
}

#[test]
fn alternatives_are_piped_and_back_references_literal() {
    // tmux's formats, recursive through alternatives.
    let source = r##"
        type tmux-format = [(text | "#{" tmux-expr "}")*]
        type tmux-expr = string@[pane_id window_name]
                       | ["#{" tmux-expr "}"]
                       | ["?" tmux-expr "," tmux-format "," tmux-format]
        type sed-subst = ["s" d: string@["/" "|"] text $d text $d]
    "##;
    let shapes = shapes(source);
    assert_has(
        &shapes,
        &[
            ("[(text ", "signature"),
            ("|", "pipe"),
            ("\"#{\"", "string"),
            ("\"}\"", "string"),
            ("*", "operator"),
            ("pane_id", "string"),
            ("window_name", "string"),
            ("|", "pipe"),
            ("\"#{\"", "string"),
            ("|", "pipe"),
            ("\"?\"", "string"),
            ("\",\"", "string"),
            ("\"s\"", "string"),
            ("$d", "literal"),
            ("$d", "literal"),
        ],
    );
}

#[test]
fn a_route_names_the_parents_flags_and_holes() {
    let source = r#"
        def git-refs []: nothing -> table<name: string, kind: string> { [] }
        extern iptables [--match(-m)*: string, --protocol(-p): string]
        extern "iptables -m state" [--state: string]
        extern "git checkout <branch: string@git-refs.name>" [--force]
        extern "git checkout --" [...paths: path]
        extern "git switch" [branch?: string@git-refs.name(kind: branch)]
    "#;
    let shapes = shapes(source);
    assert_has(
        &shapes,
        &[
            ("\"iptables ", "string"),
            ("-m", "flag"),
            (" ", "string"),
            ("state", "string"),
            ("\"", "string"),
            ("\"git checkout ", "string"),
            ("<branch: string", "signature"),
            ("@", "operator"),
            ("git-refs", "internalcall"),
            (".", "signature"),
            ("name", "string"),
            (">", "signature"),
            ("\"", "string"),
            ("\"git checkout ", "string"),
            ("--", "flag"),
            ("\"", "string"),
            ("\"git switch\"", "string"),
            ("[branch?: string", "signature"),
            ("@", "operator"),
            ("git-refs", "internalcall"),
            (".", "signature"),
            ("name", "string"),
            ("(", "signature"),
            ("kind", "string"),
            (": ", "signature"),
            ("branch", "string"),
            (")]", "signature"),
        ],
    );
}

#[test]
fn find_and_ffmpeg_read_flags_inside_types() {
    let source = r#"
        type find-expr = [find-term (("-o" | "-a")? find-term)*]
        type find-term = ["!" find-term] | ["(" find-expr ")"] | [-name: glob]
                       | [-type: string@[f d l]] | [-exec: string@(command --until [";" "+"])]
        extern find [...start: path, ...expr: find-expr]
        def ff-codecs []: nothing -> table<codec: string, stream: string> { [] }
        type ff-output = [("-c:<stream: string@[v a s d]>": string@ff-codecs.codec)* out: path]
    "#;
    let shapes = shapes(source);
    assert_has(
        &shapes,
        &[
            ("\"-o\"", "string"),
            ("|", "pipe"),
            ("\"-a\"", "string"),
            ("?", "operator"),
            ("*", "operator"),
            ("\"!\"", "string"),
            ("-name", "flag"),
            ("-type", "flag"),
            ("f", "string"),
            ("-exec", "flag"),
            ("command", "keyword"),
            ("--until", "flag"),
            ("\";\"", "string"),
            ("\"+\"", "string"),
            ("-c:", "flag"),
            ("ff-codecs", "internalcall"),
            ("codec", "string"),
            ("*", "operator"),
        ],
    );
}

/// A quoted `]` in a form's list is one of its words, not the list's end.
#[test]
fn a_forms_list_ends_outside_its_quotes() {
    let source = r#"
        extern tool [...args: string@(command --until ["]" ";"] --repeat)]
    "#;
    let shapes = shapes(source);
    assert_has(
        &shapes,
        &[
            ("command", "keyword"),
            ("--until", "flag"),
            ("[", "list"),
            ("\"]\"", "string"),
            ("\";\"", "string"),
            ("]", "list"),
            ("--repeat", "flag"),
        ],
    );
}

#[test]
fn sources_name_their_tables_and_forms() {
    let source = "
        const modes = [[name description]; [fast quick] [slow careful]]
        extern tool [--mode: string@$modes.name, --label: string@(labels streams --declare)]
    ";
    let shapes = shapes(source);
    assert_has(
        &shapes,
        &[
            ("--mode", "flag"),
            ("@", "operator"),
            ("$modes", "variable"),
            ("name", "string"),
            ("--label", "flag"),
            ("labels", "keyword"),
            ("streams", "string"),
            ("--declare", "flag"),
        ],
    );
}

#[test]
fn attributes_name_flags_and_providers() {
    let source = "
        def git-aliases [word: string] { [] }
        @at-most-one [--oneline --format]
        @last-wins [-m]
        @expand git-aliases
        extern git [--oneline, --format: string, -m*: string]
    ";
    let shapes = shapes(source);
    assert_has(
        &shapes,
        &[
            ("--oneline", "flag"),
            ("--format", "flag"),
            ("-m", "flag"),
            ("git-aliases", "internalcall"),
        ],
    );
}

#[test]
fn a_def_signature_stays_whole() {
    let shapes = shapes("def f [x: int, --y: string] {}");
    assert!(shapes.contains(&("[x: int, --y: string]".into(), "signature".into())));
}
