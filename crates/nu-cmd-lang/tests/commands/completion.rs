//! Unified completion-language specification suite: parsing, type/route/attribute validation,
//! `Shelf` router/join/spread invariants, declaration flattening, and syntax-only highlighting.

use miette::Diagnostic;
use nu_completion::{
    Answer, Asked, Atom, CallView, Catalog, Declarations, Deferred, Files, Freshness, Note,
    Provided, Router, Table, TypeDef, Verdict, World, highlight::BUDGET,
};
use nu_parser::{FlatShape, WorkingSetCatalog, flatten_block, flatten_block_with_externs, parse};
use nu_protocol::{
    BuiltinTable, Completion, DeclId, Delegation, Element, ElementKind, ExternDecl, FlagSpec,
    FlagValue, GlobalFlags, Hole, OptionalValue, ParseError, RefreshPolicy, Repeat, RoutePart,
    RuleKind, Sequence, SequenceBuiltin, Signature, Span, SpellingPart, SyntaxShape, TypeAliasId,
    ast::Expr,
    engine::{Command, EngineState, Stack, StateWorkingSet},
};
use std::{collections::HashMap, sync::Arc, time::Duration};

// Shared Declarative Test Harness (`Shelf`) & AST Helpers

struct Shelf {
    /// The declarations under test. Leaked, so that the working set the catalog lends from can
    /// live in the same struct: a test makes a handful of these.
    engine_state: &'static EngineState,
    working_set: StateWorkingSet<'static>,
    signatures: HashMap<DeclId, Arc<Signature>>,
    tables: HashMap<String, Table>,
    expansions: HashMap<String, Vec<String>>,
    kept: HashMap<(String, Option<String>), Arc<Table>>,
    syntax_only: bool,
}

impl Shelf {
    fn declarations(&self) -> WorkingSetCatalog<'_> {
        WorkingSetCatalog(&self.working_set)
    }
}

impl Declarations for Shelf {
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>> {
        self.declarations().family(head)
    }

    fn resolve_type(&self, id: TypeAliasId) -> Option<TypeDef<'_>> {
        Some(self.declarations().type_def(id))
    }
}

impl Catalog for Shelf {
    fn system(&self, table: BuiltinTable, _: &World) -> Option<Vec<(String, Option<String>)>> {
        assert!(!self.syntax_only, "highlighting asked system for {table}");
        None
    }

    fn provider_signature(&self, decl_id: DeclId) -> Option<Arc<Signature>> {
        self.signatures.get(&decl_id).cloned()
    }

    fn provide_table(
        &self,
        decl_id: DeclId,
        params: &[(String, Vec<String>)],
        _: &Asked<'_>,
    ) -> Option<Provided> {
        assert!(
            !self.syntax_only,
            "highlighting ran provider {}",
            decl_id.get()
        );
        let name = &self.signatures.get(&decl_id)?.name;
        let keyed: String = params
            .iter()
            .map(|(k, v)| format!(" {k}={}", v.join(",")))
            .collect();
        let table = self
            .tables
            .get(&format!("{name}{keyed}"))
            .or_else(|| self.tables.get(name))?;
        Some(Provided {
            table: Arc::new(table.clone()),
            freshness: Freshness::Fresh,
            envelope: None,
        })
    }

    fn expand(&self, id: DeclId, word: &str) -> Option<Vec<String>> {
        assert!(!self.syntax_only, "highlighting ran expand {}", id.get());
        self.expansions.get(word).cloned()
    }

    fn expand_names(&self, _: DeclId) -> Vec<(String, Option<String>)> {
        self.expansions.keys().map(|k| (k.clone(), None)).collect()
    }

    fn kept_table(&self, decl_id: DeclId, cwd: Option<&str>) -> Option<Arc<Table>> {
        assert!(
            !self.syntax_only,
            "highlighting read kept rows {}",
            decl_id.get()
        );
        let name = self.signatures.get(&decl_id)?.name.clone();
        self.kept.get(&(name, cwd.map(str::to_owned))).cloned()
    }
}

fn table_of(columns: &[&str], rows: &[&[&str]]) -> Table {
    let owned = |cells: &[&str]| cells.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>();
    Table::new(owned(columns), rows.iter().map(|r| owned(r))).expect("valid table")
}

fn sorted_offers(answer: Answer) -> Vec<String> {
    let mut out: Vec<String> = answer
        .offers()
        .filter(|(_, o)| o.blocked_by.is_none())
        .map(|(_, o)| o.value.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

fn parse_source(source: &str) -> (EngineState, Vec<ParseError>) {
    let mut engine_state = nu_cmd_lang::create_default_context();
    let mut working_set = StateWorkingSet::new(&engine_state);
    let _ = parse(&mut working_set, None, source.as_bytes(), false);
    let errors = working_set.parse_errors.clone();
    engine_state
        .merge_delta(working_set.render())
        .expect("merge");
    (engine_state, errors)
}

fn parse_ok(source: &str) -> EngineState {
    let (engine_state, errs) = parse_source(source);
    assert!(errs.is_empty(), "unexpected errors: {errs:#?}");
    engine_state
}

fn has_error(errs: &[ParseError], short_code: &str) -> bool {
    let expected = format!("nu::parser::{short_code}");
    errs.iter()
        .any(|err| err.code().is_some_and(|c| c.to_string() == expected))
}

impl Shelf {
    fn of(source: &str) -> Self {
        let engine_state: &'static EngineState = Box::leak(Box::new(parse_ok(source)));
        let working_set = StateWorkingSet::new(engine_state);
        let mut signatures = HashMap::new();
        working_set.traverse_commands(|_, id| {
            signatures
                .entry(id)
                .or_insert_with(|| working_set.get_decl_signature_shared(id));
        });
        Self {
            engine_state,
            working_set,
            signatures,
            tables: HashMap::new(),
            expansions: HashMap::new(),
            kept: HashMap::new(),
            syntax_only: false,
        }
    }

    fn syntax_only(mut self) -> Self {
        self.syntax_only = true;
        self
    }

    fn table(mut self, name: &str, columns: &[&str], rows: &[&[&str]]) -> Self {
        self.tables.insert(name.into(), table_of(columns, rows));
        self
    }

    fn kept(mut self, name: &str, cwd: Option<&str>, columns: &[&str], rows: &[&[&str]]) -> Self {
        let key = (name.to_owned(), cwd.map(str::to_owned));
        self.kept.insert(key, Arc::new(table_of(columns, rows)));
        self
    }

    fn answer(&self, line: &str) -> (Answer, String) {
        let (before, after) = line.split_once('⌶').unwrap_or((line, ""));
        let text = format!("{before}{after}");
        let mut atoms = Vec::new();
        let (mut hole, mut typed, mut at) = (0, 0, 0);
        for word in text.split(' ') {
            if (at..=at + word.len()).contains(&before.len()) && atoms.len() >= hole {
                hole = atoms.len();
                typed = before.len() - at;
            }
            atoms.push(Atom::bare(word, at..at + word.len()));
            at += word.len() + 1;
        }
        let router = Router {
            catalog: self,
            world: &World::Local,
        };
        (
            router.answer(&atoms, hole, typed, &|t, c| c.starts_with(t)),
            text,
        )
    }

    fn offered(&self, line: &str) -> Vec<String> {
        sorted_offers(self.answer(line).0)
    }

    fn offered_parsed(&self, line: &str) -> Vec<String> {
        let (before, after) = line.split_once('⌶').unwrap_or((line, ""));
        let text = format!("{before}{after}");
        let mut ws = StateWorkingSet::new(self.engine_state);
        let base = ws.next_span_start();
        let block = parse(&mut ws, None, text.as_bytes(), false);
        let elem = &block.pipelines[0].elements[0].expr;
        let cursor = base + before.len();
        let (atoms, hole, typed) = match &elem.expr {
            Expr::Call(c) => nu_parser::cursor::native_atoms(&ws, c, cursor, c.head.start),
            Expr::ExternalCall(h, a) => {
                nu_parser::cursor::external_atoms(&ws, h, a, cursor, h.span.start)
            }
            other => panic!("expected call, got {other:?}"),
        };
        let router = Router {
            catalog: self,
            world: &World::Local,
        };
        sorted_offers(router.answer(&atoms, hole, typed, &|t, c| c.starts_with(t)))
    }

    fn readings(&self, route: &str) -> Vec<CallView> {
        let Some(head) = route.split_whitespace().next() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for decl in self.family(head) {
            if decl.is_section() {
                continue;
            }
            let mut words: Vec<String> = decl
                .route
                .iter()
                .filter_map(|p| match p {
                    RoutePart::Word(w) => Some(w.item.clone()),
                    _ => None,
                })
                .collect();
            if let Some(first) = words.first_mut() {
                *first = head.to_owned();
            }
            if words.join(" ") == route {
                for reading in &decl.readings {
                    out.extend(CallView::variants_of(
                        self,
                        &words,
                        &decl,
                        reading,
                        &[],
                        &[],
                    ));
                }
            }
        }
        out
    }

    fn paths_in(&self, line: &str) -> Option<Option<String>> {
        self.answer(line)
            .0
            .sections
            .iter()
            .find_map(|s| match &s.verdict {
                Verdict::Deferred(Deferred::Paths(Files { cwd, .. })) => Some(cwd.clone()),
                _ => None,
            })
    }

    fn command_starts(&self, line: &str) -> Option<usize> {
        self.answer(line)
            .0
            .sections
            .iter()
            .find_map(|s| match s.verdict {
                Verdict::Deferred(Deferred::CommandLine { from_atom, .. }) => Some(from_atom),
                _ => None,
            })
    }
}

fn decl<'a>(es: &'a EngineState, name: &str) -> &'a dyn Command {
    es.get_decl(es.find_decl(name.as_bytes(), &[]).expect(name))
}

fn extern_decl<'a>(es: &'a EngineState, name: &str) -> &'a ExternDecl {
    decl(es, name).as_extern().expect("extern")
}

fn body<'a>(es: &'a EngineState, name: &str) -> &'a [Element] {
    &extern_decl(es, name).readings[0].elements
}

fn hole(element: &Element) -> &Hole {
    let ElementKind::Hole(h) = &element.kind else {
        panic!("expected hole, got {element:?}")
    };
    h
}

fn flag(element: &Element) -> &FlagSpec {
    let ElementKind::Flag(f) = &element.kind else {
        panic!("expected flag, got {element:?}")
    };
    f
}

fn alias_sequence(es: &EngineState, name: &str) -> Sequence {
    let id = es.find_type_alias(name.as_bytes(), &[]).expect(name);
    let SyntaxShape::Sequence(seq) = es.get_type_alias(id).shape.clone() else {
        panic!("{name}")
    };
    *seq
}

// 1. Completion Language Parsing, Types, Routes, Attributes & Diagnostics

#[test]
fn parse_and_validation_invariants() {
    // Extern signatures, optional groups, builtins, flag spellings, `@source` forms, `def` lending,
    // routes, attributes, `hide`, forward `type` predecls across unscoped `const`/`(...)` blocks,
    // and positive `extern --strict` call validation.
    let es = parse_ok(
        r##"
        const codecs = [[ext codec]; [webm vp9]]
        const words = [a b]
        def ssh-hosts [] { [[user host]; [alice prod]] }
        def procs [] { [[pid user]; [1 root]] }
        def git-aliases [] { [] }
        def git-refs []: nothing -> table<name: string, kind: string> { [] }
        def ff-codecs [--stream: string]: nothing -> table<codec: string, stream: string> { [] }
        type color = string@[red green]
        type ssh-target = [(user: string@ssh-hosts.user "@")? host: string@ssh-hosts.host]
        type hops = list<ssh-target>
        type quoted = record<"a@b": int, "c|d": string>
        type tmux-format = [(text | "#{" text "}")*]
        type find-term = ("!" term: find-term | -exec: string@(command --until [";" "+"]))
        def paint [c: color, h: hops, q: quoted] {}
        extern cmd [--jobs(-j): int # how many
            --verbose # say more
            -Z: string@[a b], name?: string, ...rest: int]
        extern ssh [destination: ssh-target, -J: list<ssh-target>, -i*: path, -p: int, -v*]
        export extern ps [-u: list<string@procs.user>]
        export extern ps [-f]
        do { extern ps [-g] }
        extern ffmpeg [
            -I<dir>: directory, "-c:<stream: string@[v a s d]>"*: string@ff-codecs.codec
        ]
        extern tool [
            --[no-]track(-t), --color[=]: string@[always never auto], -I*: directory,
            --files: ...path, --arg*: (name: string, value: string), -L<dir>: directory,
            -std=: string@[c11 c17], "-c:<stream: string@[v a]>": string,
            +<toolchain>: string, /MIR, -exec, source: path, --, target: path
        ]
        extern ld [...args: string]
        extern cc [
            -a: string@$codecs.codec(ext: webm), -b: string@$words, -c: string@hosts,
            -d: string@(argv-of ld), -e: string@(argv-of ld --split ","),
            -f: string@(script sh), -g: string@command, -h: string@(command --repeat),
            -k: string@ld, -l: string, "-Wl,<args>": string@(argv-of ld --split ",")
        ]
        @expand git-aliases
        extern git []
        extern "git checkout" [branch: string@git-refs.name(kind: branch), --force]
        extern iptables [--table(-t): string, --match(-m)*: string]
        extern "iptables -m state" [--state: list<string@[NEW ESTABLISHED]>]
        extern mytool [--foo]
        extern "mytool sub" [--bar]
        hide mytool
        @global [-n --context]
        @requires [--follow] [--since]
        @at-most-one [--follow --plain]
        @prefix
        @no-terminator
        @bundle
        extern kube [--namespace(-n): string, --context: string, --follow, --since: string, --plain]
        extern mi [prog: path (-a | ...files: path)]
        extern fwd-tool [...fwd-flags, arg: fwd-target]
        const unscoped_const = (1 + 1)
        (2 + 2)
        type fwd-flags = (--fast(-f))
        type fwd-target = [host: string]
        @requires [--cert] [--tls]
        @at-most-one [--json --yaml]
        extern --strict svc [
            --port(-p): int, --mode: string@[fast safe], --tls, --cert: path,
            --json, --yaml, target: string
        ]
        svc -p 8080 --mode=fast --tls --cert a.pem --json api
        svc --help
        let rest = [api]
        svc ...$rest
        "##,
    );
    let sig = decl(&es, "cmd").signature();
    let j0 = &sig.named[0];
    assert_eq!(
        (j0.long.as_str(), j0.short, &j0.arg, j0.desc.as_str()),
        ("jobs", Some('j'), &Some(SyntaxShape::Int), "how many")
    );
    assert_eq!(
        (sig.named[1].long.as_str(), &sig.named[1].arg),
        ("verbose", &None)
    );
    assert!(matches!(sig.named[2].completion, Some(Completion::List(_))));
    assert_eq!(sig.optional_positional[0].name, "name");
    assert_eq!(
        sig.rest_positional.as_ref().map(|r| r.name.as_str()),
        Some("rest")
    );

    let SyntaxShape::TypeRef(tid) = hole(&body(&es, "ssh")[0]).shape.strip_completion() else {
        panic!("expected ssh-target TypeRef")
    };
    assert_eq!(es.get_type_alias(*tid).name, "ssh-target");
    assert_eq!(
        decl(&es, "ssh").signature().required_positional[0].shape,
        SyntaxShape::String
    );
    let ElementKind::Group(ugrp) = &alias_sequence(&es, "ssh-target").branches[0].elements[0].kind
    else {
        panic!("expected optional user group")
    };
    assert_eq!(ugrp.repeat, Repeat::Optional);
    let uhole = hole(&ugrp.body.branches[0].elements[0]);
    assert_eq!(
        es.get_span_contents(uhole.shape.completion().unwrap().span),
        b"@ssh-hosts.user"
    );

    let FlagValue::Value(ps_ty) = &flag(&body(&es, "ps")[0]).value else {
        panic!()
    };
    assert_eq!(ps_ty.item.table_column(), Some("user"));
    let ElementKind::Group(fgrp) = &alias_sequence(&es, "tmux-format").branches[0].elements[0].kind
    else {
        panic!()
    };
    assert!(matches!(
        hole(&fgrp.body.branches[0].elements[0]).shape,
        SyntaxShape::SequenceBuiltin(SequenceBuiltin::Text)
    ));
    let term = alias_sequence(&es, "find-term");
    let FlagValue::Value(exec_ty) = &flag(&term.branches[1].elements[0]).value else {
        panic!()
    };
    assert_eq!(
        exec_ty.item.completion().map(|c| &c.item),
        Some(&Completion::Delegation(Delegation::Command {
            until: vec![";".into(), "+".into()],
            repeat: false,
            placeholder: None,
        }))
    );

    let tb = body(&es, "tool");
    assert_eq!(flag(&tb[0]).spellings(), ["--track", "--no-track", "-t"]);
    assert!(
        flag(&tb[1])
            .optional
            .is_some_and(|o| o.item == OptionalValue::Attached)
            && flag(&tb[2]).repeatable.is_some()
    );
    assert!(matches!(flag(&tb[3]).value, FlagValue::Variadic(_)));
    assert!(matches!(&flag(&tb[4]).value, FlagValue::Words(w) if w.len() == 2));
    assert_eq!(
        (flag(&tb[5]).text().as_str(), flag(&tb[6]).name().as_str()),
        ("-L<dir>", "std")
    );
    assert_eq!(
        (flag(&tb[7]).text().as_str(), flag(&tb[8]).text().as_str()),
        ("-c:<stream>", "+<toolchain>")
    );
    assert_eq!(
        (flag(&tb[9]).text().as_str(), flag(&tb[10]).text().as_str()),
        ("/MIR", "-exec")
    );
    assert!(matches!(tb[12].kind, ElementKind::Terminator));
    assert_eq!(
        decl(&es, "tool").signature().optional_positional[0].name,
        "target"
    );

    // Disjoint flag spelling and marker spans + glued vs typed spelling holes.
    for el in &tb[..3] {
        let f = flag(el);
        let mut spans: Vec<Span> = f
            .spelling
            .iter()
            .map(|p| match p {
                SpellingPart::Text(t) => t.span,
                SpellingPart::Hole(h) => h.name.as_ref().unwrap().span,
            })
            .chain(f.negation.as_ref().map(|n| n.span))
            .chain(f.optional.map(|o| o.span))
            .chain(f.repeatable)
            .chain(f.short.as_ref().map(|s| s.span))
            .collect();
        spans.sort_by_key(|s| s.start);
        assert!(spans.windows(2).all(|w| w[0].end <= w[1].start));
    }
    assert_eq!(
        flag(&body(&es, "ffmpeg")[0]).value,
        FlagValue::Glued { hole: 1 }
    );
    assert!(flag(&body(&es, "ffmpeg")[1]).value_hole().is_none());

    let paint = decl(&es, "paint").signature();
    assert!(matches!(
        paint.required_positional[0].completion,
        Some(Completion::List(_))
    ));
    let str_list = SyntaxShape::List(Box::new(SyntaxShape::String));
    assert_eq!(paint.required_positional[1].shape, str_list);
    let qid = es.find_type_alias(b"quoted", &[]).unwrap();
    assert!(!es.get_type_alias(qid).shape.has_completion_syntax());
    assert!(matches!(
        &flag(&body(&es, "cc")[10]).value_hole().unwrap().shape,
        SyntaxShape::WithCompletion(_, source) if matches!(
            &source.item,
            Completion::Delegation(Delegation::ArgvOf { split: Some(split), .. }) if split == ","
        )
    ));
    assert_eq!(extern_decl(&es, "ps").readings.len(), 2);
    assert!(extern_decl(&es, "iptables -m state").is_section());
    let kube = extern_decl(&es, "kube");
    let reading = &kube.readings[0];
    assert!(reading.prefix && reading.no_terminator && reading.bundle);
    assert!(matches!(&kube.readings[0].global, GlobalFlags::Flags(f) if f.len() == 2));
    let kinds: Vec<_> = kube.readings[0].rules.iter().map(|r| r.kind).collect();
    assert_eq!(kinds, [RuleKind::Requires, RuleKind::AtMostOne]);
    let ws = StateWorkingSet::new(&es);
    let fam: Vec<_> = ws
        .extern_family(b"mytool")
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(fam, [b"mytool sub".to_vec()]);
    let ElementKind::Group(mi_grp) = &body(&es, "mi")[1].kind else {
        panic!()
    };
    assert!(hole(&mi_grp.body.branches[1].elements[0]).rest);
    assert!(
        decl(&es, "fwd-tool")
            .signature()
            .named
            .iter()
            .any(|f| f.long == "fast")
    );

    for (attr, expected) in [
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
    ] {
        let pol_es = parse_ok(&format!("{attr}\ndef p [] {{ [] }}"));
        assert_eq!(
            decl(&pol_es, "p").refresh_policy(),
            Some(&expected),
            "{attr}"
        );
    }

    // Parse error matrix across every diagnostic category (including `def foo3 [-l?:int]`
    // short-flag mismatch and `extern --strict` call validation).
    assert!(matches!(
        parse_source("def foo3 [-l?:int] { $l }").1.as_slice(),
        [ParseError::Expected("short flag", _)]
    ));
    for (code, cases) in [
        (
            "parse_mismatch",
            &[
                "def foo3 [-l?:int] { $l }",
                "extern --strict s [-p: int]; s -p x",
            ][..],
        ),
        ("unknown_flag", &["extern --strict s [--ok]; s --bad"]),
        (
            "missing_flag_param",
            &["extern --strict s [--port: int]; s --port"],
        ),
        (
            "missing_positional",
            &["extern --strict s [target: string]; s"],
        ),
        (
            "route_flag_not_declared",
            &["extern a [--t: string]; extern \"a -m x\" [--s]"],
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
            &["type t = [text text]", "extern x [y: [text text]]"],
        ),
        (
            "invalid_sequence",
            &[
                r#"type sed = ["s" delim: string $delm]"#,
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
                "def f [x: string@r.n] {}",
            ],
        ),
        (
            "type_alias_used_before_definition",
            &["def f [x: Size] {}; type Size = filesize"],
        ),
        (
            "unclosed_delimiter",
            &["extern tool [x: string@(argv-of streams"],
        ),
    ] {
        for src in cases {
            let errs = parse_source(src).1;
            assert!(
                has_error(&errs, code),
                "for `{src}` expected `{code}`, got {errs:#?}"
            );
        }
    }

    for bad in [
        "def \"a<b\"[] {}",
        "@global [--missing]\nextern tool [--ok]",
        "@requires [--missing] [--ok]\nextern tool [--ok]",
        "@requires [--ok] [--missing]\nextern tool [--ok]",
        "@prefix\ndef tool [] {}",
        "extern \"moar(moor)\" []",
        "extern git []; extern \"git checkout(co) -b\" [--force]",
        "extern git []; extern \"git checkout <branch: string>\" [--force]",
        "extern git []; extern \"git checkout --\" [...paths: path]",
        "extern sed [script: [\"s\" d: string text $d]]",
        "extern qemu [-netdev: string@(labels netdevs --declare)]",
        "@refresh live --watch [a]\ndef p [] { [] }",
        "@refresh soon\ndef p [] { [] }",
        "@refresh once\nextern tool []",
        "def src [] { [] }; type opts = (--a); extern cmd [...opts@src]",
        "def src [] { [] }; extern cmd [(--a | --b)@src]",
        "def src [] { [] }; extern cmd [[--a]@src]",
        "def src [] { [] }; extern cmd [arg@src]",
        "def src [] { [] }; extern cmd [--flag@src]",
        "extern --strict s [--mode: string@[fast safe]]; s --mode slow",
        "@at-most-one [--a --b]\nextern --strict s [--a, --b]; s --a --b",
        "@requires [--cert] [--tls]\nextern --strict s [--tls, --cert: path]; s --cert a.pem",
    ] {
        assert!(
            !parse_source(bad).1.is_empty(),
            "expected error for `{bad}`"
        );
    }

    // Legacy `[context: string]` completer exemption, diamond `...type` signature/help dedup,
    // chained alias spreads, and cyclic sequence spread rejection.
    let spread_es = parse_ok(
        "def comp [context: string] { [] }
         def panes [-L: string, token: string, --place: string, buffer?: string] { [] }
         extern tmux [-L: string, --mode: string@comp]
         extern \"tmux select-pane\" [-t: string@panes.pane]
         extern --strict st [-exec: string@(command --until [';']), --[no-]c, -I<d>: path, /M, +x]
         type fmt-flags = (--json(-j), --yaml(-y), --[no-]pager)
         type left-flags = (...fmt-flags, --left(-l))
         type right-flags = (...fmt-flags, --right(-r))
         extern diamond-cmd [...left-flags, ...right-flags, --own(-o)]
         extern fwd-cli [...fwd-alias]
         type fwd-alias = fwd-seq
         type fwd-seq = (--forward(-f), --mode: string@[fast safe])",
    );
    let d_decl = decl(&spread_es, "diamond-cmd");
    for expected in ["json", "yaml", "pager", "no-pager", "left", "right", "own"] {
        assert_eq!(
            d_decl
                .signature()
                .named
                .iter()
                .filter(|f| f.long == expected)
                .count(),
            1
        );
    }
    let help = nu_engine::get_full_help(d_decl, &spread_es, &mut Stack::new(), Span::test_data());
    assert_eq!(help.matches("--json").count(), 1);
    assert!(
        decl(&spread_es, "fwd-cli")
            .signature()
            .named
            .iter()
            .any(|f| f.long == "forward")
    );
    for cyc in [
        "type a = [...a]",
        "type a = [...b]; type b = [...a]",
        "type a = [...b]; type b = [...c]; type c = [...a]",
        "type a = [([...b])?]; type b = ((--x | ...a))",
        "type a = b; type b = [...a]",
        "type a = [...b]; type b = [...a]; extern cyc [...a]",
    ] {
        let errs = parse_source(cyc).1;
        assert!(
            errs.iter()
                .any(|e| format!("{e:?}").contains("Cyclic sequence spread")),
            "{cyc}"
        );
    }
}

// 2. Unique `Shelf` Unit Invariants: Worlds, Readings, Sections, Joins & `...type` Spreads

#[test]
fn shelf_unit_invariants_joins_ledgers_and_spreads() {
    // Remote worlds, `mps` module `export extern main`, `git diff --`
    // terminator, `--placeholder "@@"`, quoted `{}` `offered_parsed`, `jq`/64-cap, `misc` table
    // joins, `kept_table` cwd ledgers, `expansions`, and `Shelf::why` (`Answer::lines`).
    let mut misc = Shelf::of(
        r#"
        const kinds = [[name ns]; [pod a] [svc b]]
        def files [] { [] }
        def toolchains [] { [] }
        def list-items [--host(-H): string] { [] }
        def aliases [] { [] }
        def jq-keys [file?: path] { [] }
        type ssh-target = [(user: string "@")? host: string (":" port: int)?]
        type jq-filter = [(" ")* "." key: string@jq-keys]
        type ext-file = [text "." ext: string@[webm mp4]]
        type host-port = [text ":" port: string@[22 80]]
        type expr = (
            -name: glob # Match file name
          | -type: string@[f d] # Match file type
        )
        extern ssh [destination: ssh-target, ...command: string@(remote destination)]
        extern git [sub?: string@[checkout commit]]
        extern "git diff" [--stat, ...revs: string@[main dev], --, ...paths: path]
        module mps {
            export def p [] { [] }
            export extern main [-e, -u: list<string@p.u>]
            export extern main [b: [(string@[a u x])+]]
        }
        use mps
        extern find [...start: path, -exec: string@(command --until [";" "+"])]
        extern runner [-x: string@(command --until [";"] --placeholder "@@")]
        extern jq [(--from-file(-f): path | filter: jq-filter), file?: path]
        extern br [((--a --b) | --c)?, --d]
        extern k [--ns: string, kind: string@$kinds.name, name: string@[x y]]
        extern k [--ns: string, file: path, mode: string@[r w]]
        extern t [-C: directory@cwd, f: string@files.name, mode: string@[r w]]
        extern t [-C: directory@cwd, x: path, y: string@[p q]]
        extern t2 ["-C<dir>": directory@cwd, -X: directory@cwd, f: string@files.name, m: string@[r]]
        extern t2 ["-C<dir>": directory@cwd, -X: directory@cwd, x: path, y: string@[p]]
        extern envc [-C: directory@cwd, ...c: string@command]
        extern env [...e: [n: string@[HOME PATH] "=" text], -u: string@env, ...c: string@command]
        @bundle
        extern tar [-x, -c, -b: int@[10 20], -f: path, ...files: path]
        extern nice [--adjustment(-n): int, -<adjustment>: int, ...command: string@command]
        extern pm [(--sync(-S) | --query(-Q))]
        extern "pm -S" [--refresh(-y)*, --sysupgrade(-u)*, pkg?: string@[ripgrep fd]]
        extern "pm -Q" [--info(-i)]
        extern myfind [...start: path, ...expr: expr]
        @requires [--tls-cert] [--tls]
        extern srv [(--http | --grpc)?, --tls, --tls-cert: path, --once]
        extern pod [(--help | --version)]
        @expand aliases
        extern pod [--remote]
        extern "pod run" [--rm]
        extern cli [--human(-H), item: string@list-items.item]
        extern kvcmd [-o: ext-file, -p: host-port]
        extern myssh [dest?: [(u: string "@")? h: string@toolchains (":" p: int)?]]
        extern "git switch" [branch?: string@[feature main], start_point?: string@[HEAD v1.0]]
        extern "git annotate" [(rev: string@[HEAD])?, kind: string@[blob]]
        "#,
    )
    .table(
        "jq-keys file=data.json",
        &["key"],
        &[&["name"], &["version"]],
    )
    .kept("files", Some("/d"), &["name"], &[&["here"]])
    .kept("files", None, &["name"], &[&["home"]])
    .table("toolchains", &["value"], &[&["stable"], &["nightly"]])
    .table("list-items", &["item"], &[&["local-item"]])
    .table("list-items host=true", &["item"], &[&["wrong-item"]]);
    misc.expansions.insert("ru".into(), vec!["run".into()]);

    // What runs on a host completes from what is declared, in the world of that host.
    assert_eq!(misc.offered("ssh bob@staging:22 git ch⌶"), ["checkout"]);
    assert_eq!(misc.offered("ssh prod git ch⌶"), ["checkout"]);
    assert_eq!(
        (misc.readings("mps").len(), misc.readings("jq").len()),
        (2, 2)
    );
    assert!(misc.offered("mps au⌶").contains(&"x".to_owned()));
    assert_eq!(misc.paths_in("git diff main -- ⌶"), Some(None));
    assert_eq!(misc.command_starts("find . -exec rm -r⌶"), Some(3));
    for quoted in ["'{}'", r#""{}""#, "r#'{}'#"] {
        assert_eq!(
            misc.offered_parsed(&format!("find . -exec rm {quoted} ⌶")),
            ["+", ";", "{}"]
        );
    }
    let many: String = (0..8)
        .map(|i| format!("(--f{i} | p{i}: string@[v{i}])"))
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        Shelf::of(&format!("extern many [{many}]"))
            .readings("many")
            .len(),
        64
    );

    // Each value of a flag that may come again keeps its section open; a later value of one
    // given once, or that a `( … )*` group repeats, overrides the earlier.
    for (flag, keeps_state) in [
        ("--match(-m)*: string", true),
        ("--match(-m): string", false),
        ("(--match(-m): string)*", false),
    ] {
        let ipt = Shelf::of(&format!(
            "extern iptables [{flag}]\n\
             extern \"iptables -m state\" [--state: string]\n\
             extern \"iptables -m comment\" [--comment: string]"
        ));
        let both = ipt.offered("iptables -m state -m comment --⌶");
        assert_eq!(both.contains(&"--state".to_owned()), keeps_state);
        assert!(both.contains(&"--comment".to_owned()));
    }

    for (line, expected) in [
        ("git diff main d⌶", &["dev"][..]),
        ("runner -x echo ⌶", &["@@"]),
        ("runner -x echo @@ ⌶", &[";", "@@"]),
        ("jq .⌶ data.json", &["name", "version"]),
        ("br --a --⌶", &["--b", "--d"]),
        ("k --ns a pod ⌶", &["r", "w", "x", "y"]),
        ("k --ns b pod ⌶", &["r", "w"]),
        ("t -C /d here ⌶", &["p", "q", "r", "w"]),
        ("t -C /d home ⌶", &["p", "q"]),
        ("t2 -C/d here ⌶", &["p", "r"]),
        ("t2 -C/d home ⌶", &["p"]),
        ("envc -C /d t here ⌶", &["p", "q", "r", "w"]),
        ("envc -C /d t home ⌶", &["p", "q"]),
        ("tar xbf ⌶", &["10", "20"]),
        ("pm -Syu ⌶", &["fd", "ripgrep"]),
        ("pod ⌶", &["ru", "run"]),
        ("pod ru --⌶", &["--rm"]),
        ("cli -H ⌶", &["local-item"]),
        ("kvcmd -o my.clip.⌶", &["mp4", "webm"]),
        // Text runs to the last literal before a final part, `:` as `.` above.
        ("kvcmd -p a:b:⌶", &["22", "80"]),
        ("myssh nobody⌶", &[":", "@"]),
        ("git switch ⌶", &["feature", "main"]),
        ("git switch main ⌶", &["HEAD", "v1.0"]),
        ("git annotate ⌶", &["HEAD", "blob"]),
    ] {
        assert_eq!(misc.offered(line), expected, "{line}");
    }
    assert_eq!(misc.offered("env HOME=1 PATH=2 git ch⌶"), ["checkout"]);
    assert_eq!(misc.command_starts("env HOME=1 PATH=2 cargo ch⌶"), Some(3));
    assert_eq!(misc.command_starts("env HOME=⌶"), None);
    assert_eq!(misc.command_starts("nice -10 gi⌶"), Some(2));
    let cluster = misc.offered("pm -Sy⌶");
    assert!(cluster.contains(&"-Syu".to_owned()) && !cluster.contains(&"-SyQ".to_owned()));
    assert!(misc.answer("myfind . -⌶").0.offers().any(|(_, o)| {
        o.value == "-name" && o.description.as_deref() == Some("Match file name")
    }));
    let srv: HashMap<_, _> = misc
        .answer("srv --http --once --⌶")
        .0
        .offers()
        .map(|(_, o)| (o.value.clone(), o.blocked_by.clone()))
        .collect();
    assert!(!srv.contains_key("--http") && !srv.contains_key("--once"));
    assert!(srv["--grpc"].is_some() && srv["--tls-cert"].is_some() && srv["--tls"].is_none());
    let (pending, _) = misc.answer("srv --tls-cert x --⌶");
    assert!(pending.sections.iter().flat_map(|s| &s.notes).any(
        |note| matches!(note, Note::MissingObligation(rule, _) if *rule == RuleKind::Requires)
    ));
}

// 3. Declaration Flattening, Span Monotonicity & Syntax-Only `Role` / `BUDGET` Invariants

fn shapes(source: &str) -> Vec<(String, String)> {
    let es = nu_cmd_lang::create_default_context();
    let mut ws = StateWorkingSet::new(&es);
    let block = parse(&mut ws, None, source.as_bytes(), false);
    assert!(ws.parse_errors.is_empty(), "{:#?}", ws.parse_errors);
    let flattened = flatten_block(&ws, &block);
    assert!(
        flattened
            .windows(2)
            .all(|w| w[0].0.start < w[0].0.end && w[0].0.end <= w[1].0.start)
    );
    flattened
        .into_iter()
        .map(|(sp, sh)| {
            (
                String::from_utf8_lossy(ws.get_span_contents(sp)).into_owned(),
                sh.as_str().trim_start_matches("shape_").to_owned(),
            )
        })
        .collect()
}

#[test]
fn declaration_flattening_highlighting_roles_and_budget() {
    let s = shapes(
        r##"
        const modes = [[name]; [fast]]
        def git-refs []: nothing -> table<name: string, kind: string> { [] }
        def git-aliases [word: string] { [] }
        type ssh-target = [(user: string "@")? host: string (":" port: int)?]
        type tmux-format = [(text | "#{" text "}")*]
        type sed-subst = ["s" d: string@["/" "|"] text "/" text "/"]
        @at-most-one [--oneline --format]
        @expand git-aliases
        extern iptables [--oneline, --format: string, --match(-m)*: string]
        extern "iptables -m state" [
            --[no-]track(-t), --color[=]: string, -I<dir>: directory, --mode: string@$modes.name,
            ...args: string@(command --until ["]" ";"] --repeat)
        ]
        extern git []
        extern "git checkout" [branch: string@git-refs.name, --oneline, --format: string]
        def f [x: int, --y: string] {}
        "##,
    );
    let mut rest = s.iter();
    for (text, shape) in [
        ("\"@\"", "string"),
        ("?", "operator"),
        ("|", "pipe"),
        ("\"|\"", "string"),
        ("--oneline", "flag"),
        ("git-aliases", "internalcall"),
        ("-m", "flag"),
        ("[no-]", "operator"),
        ("[=]", "operator"),
        ("$modes", "variable"),
        ("command", "keyword"),
        ("--until", "flag"),
        ("\"]\"", "string"),
        ("--repeat", "flag"),
        ("git-refs", "internalcall"),
        ("[x: int, --y: string]", "signature"),
    ] {
        assert!(
            rest.any(|(t, sh)| t == text && sh == shape),
            "missing `{text}`:{shape}"
        );
    }

    let spread_src = "def hosts [] { [] }\ntype base-opts = [--verbose(-v), --host: string@hosts]\n\
        export extern my-tool [...base-opts, target?: path]\nmy-tool -v --host prod ./app.yaml";
    for src in [
        spread_src,
        "type incomplete =",
        "export type пустой =",
        "type общ = (--тихо(-т))\nexport extern \"ут в\" [...общ, ц?: string@[р 🦀]]\nут -т в 🦀",
    ] {
        let es = nu_cmd_lang::create_default_context();
        let mut ws = StateWorkingSet::new(&es);
        let base = ws.next_span_start();
        let block = parse(&mut ws, None, src.as_bytes(), false);
        let check_mono = |spans: &[(Span, FlatShape)]| {
            let mut prev = base;
            for (sp, _) in spans {
                assert!(sp.start < sp.end && sp.start >= prev && sp.end <= base + src.len());
                assert!(src.is_char_boundary(sp.start - base));
                assert!(src.is_char_boundary(sp.end - base));
                prev = sp.end;
            }
        };
        let (raw, rich) = (
            flatten_block(&ws, &block),
            flatten_block_with_externs(&ws, &block),
        );
        check_mono(&raw);
        check_mono(&rich.shapes);
        check_mono(&rich.extern_shapes);
        if src == spread_src {
            let toks: Vec<_> = raw
                .iter()
                .map(|(sp, sh)| (&src[(sp.start - base)..(sp.end - base)], sh))
                .collect();
            assert!(toks.contains(&("...", &FlatShape::Operator)));
            assert!(toks.contains(&("base-opts", &FlatShape::Keyword)));
        }
    }

    // Syntax-only `BUDGET` bound on a recursive grammar, without running providers. The budget
    // counts the work done and reads no clock: a word within it is read, on the words it covers,
    // and one past it is given up on, however long it is.
    let hl_shelf =
        Shelf::of(r##"type tmux-fmt = [(text | "#{" tmux-fmt "}")*]; extern tmux [-F: tmux-fmt]"##)
            .syntax_only();
    let highlighted = |opened: usize| {
        let arg = "#{".repeat(opened);
        let atoms = [
            Atom::bare("tmux", 0..4),
            Atom::bare("-F", 5..7),
            Atom::bare(&arg, 8..8 + arg.len()),
        ];
        let line = 8 + arg.len();
        nu_completion::highlight(&hl_shelf, &atoms, BUDGET)
            .map(|hl| hl.spans.iter().all(|p| p.span.end <= line))
    };
    assert_eq!(highlighted(10), Some(true));
    assert_eq!(highlighted(100_000), None);
}

/// What `extern --strict` reports of each call, each call parsed after the declarations.
fn strict_errors(declarations: &str, calls: &[&str]) -> Vec<Vec<String>> {
    let engine_state = parse_ok(declarations);
    calls
        .iter()
        .map(|call| {
            let mut working_set = StateWorkingSet::new(&engine_state);
            let _ = parse(&mut working_set, None, call.as_bytes(), false);
            working_set
                .parse_errors
                .iter()
                .map(|err| err.to_string())
                .collect()
        })
        .collect()
}

#[test]
fn strict_calls_are_routed_and_read_as_completion_reads_them() {
    // Options before a subcommand are the options of the command they follow, and `@global` ones
    // count toward the subcommand's rules.
    let routed = strict_errors(
        "@global [--repository --profile]
         extern --strict jj [--repository(-R): string, --profile: string, --no-pager]
         @at-most-one [--profile --at-op]
         extern --strict \"jj log\" [-r*: string, --limit(-n): int, --at-op: string, --instances: ...string]",
        &[
            "jj -R repo log -r @",
            "jj -R repo --no-pager log -n 3",
            "jj -R repo log --bogus",
            "jj -R repo log -n many",
            "jj --profile p log --at-op o",
            "jj log --instances a b",
            "jj log --instances",
        ],
    );
    let counts: Vec<usize> = routed.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 1, 1, 1, 0, 1], "{routed:#?}");

    // A value is checked by the grammar that completes it.
    let values = strict_errors(
        "const FMT = {pdf: \"PDF document\", svg: \"SVG graphic\"}
         type port-vis = [port: int \":\" visibility: string@[public private org]]
         extern --strict render [--format: string@$FMT, ...ports: port-vis]",
        &[
            "render --format pdf 8080:public 3000:org",
            "render --format docx",
            "render 8080:bogus",
            "render http:public",
        ],
    );
    let counts: Vec<usize> = values.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1, 1, 1], "{values:#?}");

    // A root reading's required group is its own, not its subcommands'.
    let readings = strict_errors(
        "@global
         extern --strict tool [--account: string]
         extern --strict tool [(--help(-h) | --version(-v))]
         extern --strict \"tool sub\" []",
        &["tool sub", "tool --account a sub", "tool --version"],
    );
    assert!(readings.iter().all(Vec::is_empty), "{readings:#?}");
}

#[test]
fn an_optional_value_is_the_next_word_unless_it_is_an_option() {
    let declarations = "extern --strict \"cargo build\" [--bin?: string@[demo tool], --release]";
    let checked = strict_errors(
        declarations,
        &[
            "cargo build --bin",
            "cargo build --bin --release",
            "cargo build --bin demo --release",
            "cargo build --bin=tool",
            "cargo build --bin nope",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 0, 0, 1], "{checked:#?}");

    let shelf = Shelf::of(declarations);
    assert_eq!(shelf.offered("cargo build --bin ⌶"), ["demo", "tool"]);
    assert_eq!(shelf.offered("cargo build --bin -⌶"), ["--release"]);
    assert_eq!(shelf.offered("cargo build --bin demo -⌶"), ["--release"]);
    let (_, errs) = parse_source("def f [--bin?: string] {}");
    assert!(has_error(&errs, "extern_only_syntax"), "{errs:#?}");
}

#[test]
fn options_first_leaves_the_words_after_the_first_positional_to_it() {
    let declarations = "@options-first
        extern --strict python3 [-c: string, -u, script?: path, ...args: string]";
    let checked = strict_errors(
        declarations,
        &["python3 -u script.py --port 80", "python3 --port 80"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1], "{checked:#?}");
    let shelf = Shelf::of(declarations);
    assert_eq!(shelf.offered("python3 -⌶"), ["-c", "-u"]);
    assert!(shelf.offered("python3 script.py -⌶").is_empty());

    // It is the reading's: another reading of the command reads its options as before.
    let declarations = "extern --strict dmd [-O, ...files: path]
        @options-first
        extern --strict dmd [-O, -run, script: path, ...args: string]";
    let checked = strict_errors(declarations, &["dmd app.d -O", "dmd -run app.d --x"]);
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0], "{checked:#?}");
    assert_eq!(Shelf::of(declarations).offered("dmd app.d -⌶"), ["-O"]);
}

#[test]
fn a_word_is_read_wherever_its_parts_fit() {
    let shelf = Shelf::of(
        r#"def revs []: nothing -> table<value: string> { [] }
           type revset = [rev: string@revs.value ("-")* ("::")?]
           extern jj [-r: revset]"#,
    )
    .table("revs", &["value"], &[&["main"], &["sub-main"]]);
    assert_eq!(shelf.offered("jj -r sub-m⌶"), ["sub-main"]);
    assert_eq!(shelf.offered("jj -r sub-main::⌶"), Vec::<String>::new());
    let checked = strict_errors(
        r#"type warning = ["FS" code: int | name: string@[unused]]
           extern --strict fsc [--warn: warning]"#,
        &["fsc --warn FS0026", "fsc --warn unused", "fsc --warn FSx"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 1], "{checked:#?}");
    // After a value whose end is known, a word begins where it is written.
    let checked = strict_errors(
        r#"extern --strict erl ["+M<alloc: string@[E S]>as": string@[bf gf]]"#,
        &["erl +MEas bf", "erl +MXas bf"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    // `+MXas` is no flag, and `bf` then no positional `erl` takes.
    assert_eq!(counts, [0, 2], "{checked:#?}");
    // Each glued flag that may read the word offers what it reads next.
    let shelf =
        Shelf::of(r#"extern erl ["+M<a: string@[E S]>as": string, "+M<b: string@[E S]>mmc": int]"#);
    assert_eq!(shelf.offered("erl +ME⌶"), ["as", "mmc"]);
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
    .table("opts", &["value"], &[&["env"], &["region"]]);
    assert_eq!(
        shelf.offered("mask deploy --⌶"),
        ["--verbose", "env", "region"]
    );
    assert_eq!(shelf.offered("mask deploy --v⌶"), ["--verbose"]);
    assert_eq!(shelf.offered("jj -R repo log -⌶"), ["-r"]);
}

#[test]
fn strict_calls_report_extra_positionals_unless_an_alias_may_expand_them() {
    let checked = strict_errors(
        "extern --strict tool [file: string]
         def aliases []: nothing -> table<name: string, expansion: string> { [] }
         @expand aliases
         extern --strict vcs [--version]
         extern --strict \"vcs log\" [-n: int]",
        &["tool a", "tool a b", "vcs log -n 3", "vcs co -b x"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1, 0, 0], "{checked:#?}");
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
    assert_eq!(shelf.offered("t --o ⌶"), ["a", "b", "x="]);
    assert!(shelf.offered("t --d decimal_len:⌶").is_empty());
    assert!(shelf.offered("t --c nightly-⌶").is_empty());
    assert_eq!(shelf.offered("t --m lim=1⌶"), ["k", "m"]);
    assert_eq!(shelf.offered("t --s -comm⌶"), ["committerdate"]);
    assert_eq!(shelf.offered("t ⌶"), ["bar", "foo"]);
    // A source goes on the type whose values it lists, not after a whole union.
    let (_, errors) = parse_source("extern bad [n: oneof<int, string>@[foo bar]]");
    assert!(has_error(&errors, "invalid_sequence"), "{errors:?}");
}

#[test]
fn a_double_dash_among_a_flag_s_words_ends_the_options() {
    let declarations = "extern --strict R [--vanilla, --args?: (--, ...args: string), file?: path]
        extern --strict tcsh [-f, -b: (--, script: path, ...args: string), script?: path]";
    let checked = strict_errors(
        declarations,
        &[
            "R --vanilla --args --foo bar -x",
            "R --args",
            "R --vanilla --bogus",
            "tcsh -f -b run.csh -v -x",
            "tcsh -b",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 1, 0, 1], "{checked:#?}");
    let shelf = Shelf::of(declarations);
    assert!(shelf.offered("R --args --x -⌶").is_empty());
    assert!(shelf.offered("tcsh -b run.csh -⌶").is_empty());
    assert_eq!(shelf.offered("R --va⌶"), ["--vanilla"]);
    let (_, errors) = parse_source("extern bad [--run: (main: string, --)]");
    assert!(has_error(&errors, "invalid_sequence"), "{errors:?}");
}

#[test]
fn spellings_read_as_the_program_reads_them() {
    let checked = strict_errors(
        r#"extern --strict erl [+A: int, --p=: [i: int "=" c: text], --[no]color(-c --colour)]"#,
        &[
            "erl +A10",
            "erl +Ax",
            r#"erl --p="5=red""#,
            "erl --nocolour --colour",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1, 0, 0], "{checked:#?}");
    // A table whose values ignore case joins a value written in any case.
    let shelf = Shelf::of(
        r#"const C = {options: {case_sensitive: false}, completions: {ACL: ""}}
           const T = {options: {case_sensitive: false}, completions: [[redis_cmd subcmd]; [ACL CAT] [GET x]]}
           extern t [redis_cmd?: string@$C, subcmd?: string@$T.subcmd]"#,
    );
    assert_eq!(shelf.offered("t acl ⌶"), ["CAT"]);
}

#[test]
fn a_choice_inside_a_choice_offers_each_of_its_alternatives() {
    let shelf =
        Shelf::of(r#"extern t [target: string, ("get" | "set" ("a" | "b" val: string | "c"))]"#);
    assert_eq!(shelf.offered("t x ⌶"), ["get", "set"]);
    assert_eq!(shelf.offered("t x set ⌶"), ["a", "b", "c"]);
}

#[test]
fn a_constant_s_values_are_offered_as_they_are_written() {
    // A record whose `completions` describes a value is one of values, no completer's answer.
    let shelf = Shelf::of(
        r#"const K = {completions: "Shell completions", man: "Manpage"}
           const W = {all: "Every warning", none: "No warnings"}
           extern t [-W[=]: string@$W, k?: string@$K]"#,
    );
    assert_eq!(shelf.offered("t ⌶"), ["completions", "man"]);
    // A flag's attached forms offer a constant's values, as a list's.
    assert_eq!(shelf.offered("t -W⌶"), ["-W", "-Wall", "-Wnone"]);
    let (_, errors) = parse_source("extern bad [--long (-s --alt)]");
    assert!(has_error(&errors, "invalid_sequence"), "{errors:?}");
}

#[test]
fn a_flag_may_take_the_rest_of_the_call_as_a_command_line() {
    let declarations = "extern --strict t [-c: ...string@command, -v, file?: string]";
    let checked = strict_errors(
        declarations,
        &["t -c git status", "t -v -c rm -rf x", "t --help -v", "t -c"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 0, 1], "{checked:#?}");
    let shelf = Shelf::of(declarations);
    assert_eq!(shelf.command_starts("t -v -c git ch⌶"), Some(3));
    // The command line is a call of the command it names, checked when that one is strict.
    let checked = strict_errors(
        "extern --strict t [-c: ...string@command]
         extern --strict sudo [...command: string@command]
         extern --strict git [--quiet]",
        &["t -c git --quiet", "t -c git --bogus", "sudo git --bogus"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1, 1], "{checked:#?}");

    // A `--` where a command line begins is no part of it, after the options have ended too.
    let shelf = Shelf::of("@options-first\nextern mosh [host: string, ...cmd: string@command]");
    assert_eq!(shelf.command_starts("mosh host -- to⌶"), Some(3));
}

#[test]
fn numbers_a_provider_gives_are_offered_by_value() {
    let shelf = Shelf::of(
        "def jobs []: nothing -> table<value: string> { [] }
         extern make [-j: string@jobs.value]",
    )
    .table("jobs", &["value"], &[&["1"], &["10"], &["11"], &["2"]]);
    let (answer, _) = shelf.answer("make -j ⌶");
    let section = &answer.sections[0];
    let values: Vec<&str> = section.offers.iter().map(|o| o.value.as_str()).collect();
    assert!(section.ordered);
    assert_eq!(values, ["1", "2", "10", "11"]);
}

#[test]
fn a_negative_number_is_a_value_unless_the_command_spells_a_flag_so() {
    let checked = strict_errors(
        "extern --strict ssh [(-4 | -6)?, -v, host: string, ...command: string]
         extern --strict calc [-e: string, n: number]",
        &[
            "ssh -4 web uptime",
            "ssh -4 -6 web",
            "ssh web tail -10",
            "calc -1e5",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1, 0, 0], "{checked:#?}");
}

#[test]
fn a_group_of_one_asks_for_what_it_writes() {
    let declarations = "extern --strict chown [--from: string, (--reference: path), ...files: path]
        extern --strict chown [--from: string, owner: string, ...files: path]";
    let checked = strict_errors(
        declarations,
        &["chown --reference a.txt f", "chown root f", "chown"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 1], "{checked:#?}");
    assert_eq!(
        Shelf::of(declarations).offered("chown --from a -⌶"),
        ["--reference"]
    );
}

#[test]
fn a_flag_may_require_a_positional() {
    let checked = strict_errors(
        "@requires [--edit-page] [command]
         extern --strict tldr [command?: string, --edit-page, --update]",
        &[
            "tldr --edit-page tar",
            "tldr --edit-page",
            "tldr --update",
            "tldr tar",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1, 0, 0], "{checked:#?}");
    let (_, errs) =
        parse_source("@requires [--edit-page] [cmd]\nextern tldr [command?: string, --edit-page]");
    assert!(!errs.is_empty(), "a need that names no flag or positional");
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
    .table("sessions", &["session"], &[&["main"], &["work"]])
    .table(
        "windows",
        &["session", "window"],
        &[&["main", "editor"], &["main", "logs"], &["work", "build"]],
    );
    assert_eq!(shelf.offered("tm -t work:⌶"), ["build"]);
    assert_eq!(shelf.offered("tm -t ⌶"), ["main", "work"]);
}

#[test]
fn a_list_offers_the_values_its_items_have_not_given() {
    let shelf = Shelf::of("extern ip [--state: list<string@[new established related]>]");
    assert_eq!(
        shelf.offered("ip --state new,⌶"),
        ["established", "related"]
    );
    assert_eq!(shelf.offered("ip --state new,related,⌶"), ["established"]);
}

#[test]
fn a_section_may_open_inside_another() {
    let declarations = r#"extern pac [--query(-Q), --sync(-S)]
        extern "pac -Q" [--owns(-o): path, --info(-i)]
        extern "pac -Q -o" [--quiet(-q)]"#;
    let shelf = Shelf::of(declarations);
    assert_eq!(
        shelf.offered("pac -Q -o x --⌶"),
        ["--info", "--quiet", "--sync"]
    );
    assert_eq!(shelf.offered("pac -Q --⌶"), ["--info", "--owns", "--sync"]);
}

#[test]
fn a_group_of_one_negatable_flag_asks_for_either_spelling() {
    let checked = strict_errors(
        "extern --strict p [(--[no-]delete(-d))]",
        &["p --delete", "p --no-delete", "p"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 1], "{checked:#?}");
}

#[test]
fn a_word_no_value_of_its_set_does_not_derail_what_follows() {
    let shelf = Shelf::of(
        r#"const C = {a: "x"}
           extern f [(-perm: [m: string@$C] | -name: string)*]"#,
    );
    assert_eq!(shelf.offered("f -perm b -⌶"), ["-name", "-perm"]);
    let checked = strict_errors(
        r#"const C = {a: "x"}
           extern --strict p [-e: string@$C]"#,
        &["p -e a", "p -e b"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1], "{checked:#?}");
}

#[test]
fn a_provider_s_value_inside_a_word_is_matched_from_its_start() {
    let shelf = Shelf::of(
        r#"def nets []: nothing -> table<name: string> { [] }
           type net = string@nets.name | [net: string@nets.name ":" o: string]
           extern dk [--n: net]"#,
    )
    .table("nets", &["name"], &[&["backend"], &["frontend"]]);
    assert_eq!(shelf.offered("dk --n back⌶"), ["backend"]);
    assert!(shelf.offered("dk --n backend:⌶").is_empty());
}

#[test]
fn a_parameter_of_an_extern_may_be_of_either_of_two_types() {
    let declarations = r#"const FORMATS = {json: "JSON", yaml: "YAML"}
        extern --strict conv [--format: string@$FORMATS | string, --sort: ["asc"] | ["desc"], file?: path]"#;
    let checked = strict_errors(
        declarations,
        &[
            "conv --format json",
            "conv --format toml",
            "conv --sort desc a.txt",
            "conv --sort up",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 0, 1], "{checked:#?}");
    let shelf = Shelf::of(declarations);
    assert_eq!(shelf.offered("conv --format ⌶"), ["json", "yaml"]);
    assert_eq!(shelf.offered("conv --sort ⌶"), ["asc", "desc"]);
}

#[test]
fn a_type_may_be_either_of_two_wherever_a_type_is_written() {
    let declarations = r#"const LEVELS = {warn: "Warnings", info: "Information"}
        type shared = (--first, --format: string@$LEVELS | string, --second)
        extern --strict log [(--quiet | --level: string@$LEVELS | string)?, ...shared]
        extern --strict mpv [--vo=: string@[gpu x11] | string, --tags: list<string@[a b] | string>]"#;
    let checked = strict_errors(
        declarations,
        &[
            "log --first --second",
            "log --level custom --format other",
            "log --quiet --level warn",
            "mpv --vo=gpu --tags a,zzz",
            "mpv --vo=custom",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 1, 0, 0], "{checked:#?}");
    let shelf = Shelf::of(declarations);
    assert_eq!(shelf.offered("log --level ⌶"), ["info", "warn"]);
    assert_eq!(shelf.offered("log --format ⌶"), ["info", "warn"]);
    assert_eq!(shelf.offered("mpv --vo=⌶"), ["gpu", "x11"]);
    assert_eq!(shelf.offered("mpv --tags a,⌶"), ["b"]);
}

#[test]
fn a_reading_whose_list_a_word_is_no_value_of_is_dropped() {
    let shelf = Shelf::of(
        "extern t [option: string@[a b], value?: string@[x]]
         extern t [option: string@[c d], value?: string@[y]]",
    );
    assert_eq!(shelf.offered("t a ⌶"), ["x"]);
    assert_eq!(shelf.offered("t c ⌶"), ["y"]);
}

#[test]
fn strict_reads_a_grammar_of_words_as_completion_does() {
    let checked = strict_errors(
        "type expr = ((-type: string@[f d] | -name: string)*)
         extern --strict fd3 [...e: expr]
         extern --strict jqx [--arg*: (name: string, value: int)]",
        &[
            "fd3 -type f -name x",
            "fd3 -type q",
            "jqx --arg a 1",
            "jqx --arg a b",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1, 0, 1], "{checked:#?}");
}

#[test]
fn a_value_spelled_like_an_option_is_its_positional() {
    let declarations = r#"extern --strict nc2 [listen: string@["--listen=-"], port: int@[8080]]"#;
    let shelf = Shelf::of(declarations);
    assert_eq!(shelf.offered("nc2 --listen=- ⌶"), ["8080"]);
    let checked = strict_errors(
        declarations,
        &["nc2 --listen=- 8080", "nc2 --listen=- 8080 2"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1], "{checked:#?}");
    // It is no short flag with a value glued to it either.
    let checked = strict_errors(
        r#"@options-first
           extern --strict lfe [-e*: string, term: string@["-extra"], ...args: string]"#,
        &["lfe -extra --raw 1", "lfe -e x -extra --raw"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0], "{checked:#?}");
}

#[test]
fn a_bare_global_marks_the_flags_of_its_own_reading() {
    let shelf = Shelf::of(
        r#"extern gc [--version]
           @global
           extern gc [--verbose]
           extern "gc sub" [--x]"#,
    );
    assert_eq!(shelf.offered("gc sub --⌶"), ["--verbose", "--x"]);
}

#[test]
fn a_command_attached_to_its_flag_completes_as_a_command_name() {
    let shelf = Shelf::of("extern fp [--command: string@command, app: string@[org.app]]");
    assert_eq!(shelf.command_starts("fp --command=bas⌶"), Some(1));
    assert_eq!(shelf.offered("fp --command=bash ⌶"), ["org.app"]);
    // A command's name in the next word is that word alone; what follows is the call's.
    assert_eq!(shelf.command_starts("fp --command bas⌶"), Some(2));
    assert_eq!(shelf.offered("fp --command bash ⌶"), ["org.app"]);
    let checked = strict_errors(
        "extern --strict bat [--pager: string@command, file?: path]",
        &["bat --pager less file.rs", "bat --pager less file.rs extra"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1], "{checked:#?}");
}

#[test]
fn a_flag_may_leave_out_its_values_or_its_last_words() {
    let declarations = "extern --strict tp [
            --out?: ...string@[Html Lcov], --bin: string@[a b],
            --callers-of: (pattern: string, depth?: int), file?: path
        ]";
    let checked = strict_errors(
        declarations,
        &[
            "tp --out",
            "tp --out Html Lcov --bin a",
            "tp --out --bin a",
            "tp --callers-of x",
            "tp --callers-of x 3",
            "tp --callers-of x --bin a",
            "tp --callers-of",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 0, 0, 0, 0, 1], "{checked:#?}");
    let shelf = Shelf::of(declarations);
    assert_eq!(shelf.offered("tp --out ⌶"), ["Html", "Lcov"]);
    assert_eq!(shelf.offered("tp --out Html --bin ⌶"), ["a", "b"]);

    // A flag's words may end in a rest, as a script's arguments after it do.
    let declarations = "extern --strict pwsh [-File: (script: path, ...args: string), -NoLogo]";
    let checked = strict_errors(
        declarations,
        &[
            "pwsh -NoLogo -File a.ps1 x y",
            "pwsh -File a.ps1",
            "pwsh -File",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 1], "{checked:#?}");
}

#[test]
fn a_global_flag_before_a_subcommand_opens_its_section() {
    let shelf = Shelf::of(
        r#"@global [-Z]
           extern sc [-Z: string@[unstable-options]]
           extern "sc check" [--x]
           extern "sc check -Z unstable-options" [--witness-hints]"#,
    );
    for line in [
        "sc check -Z unstable-options --⌶",
        "sc -Z unstable-options check --⌶",
    ] {
        assert!(
            shelf.offered(line).contains(&"--witness-hints".to_owned()),
            "{line}"
        );
    }
    assert!(
        !shelf
            .offered("sc check --⌶")
            .contains(&"--witness-hints".to_owned())
    );
}

#[test]
fn strict_reports_a_word_that_names_no_subcommand() {
    let checked = strict_errors(
        r#"extern --strict pa [--v]
           extern --strict "pa diff" [first?: string]
           extern --strict lone [--v]"#,
        &[
            "pa diff a",
            "pa unexpected more words",
            "pa diff a b",
            "lone any words",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    // The words after an unknown subcommand are its own; `lone` names no positional, so it takes
    // none.
    assert_eq!(counts, [0, 1, 1, 2], "{checked:#?}");
}

#[test]
fn strict_checks_the_words_a_rest_hands_to_another_extern() {
    let checked = strict_errors(
        "extern --strict cg [--release, --bin: string@[app]]
         extern --strict zig [--zig-only, ...args: string@(argv-of cg)]",
        &[
            "zig --zig-only --release --bin app",
            "zig --release --bin nope",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1], "{checked:#?}");
}

#[test]
fn strict_reads_a_glued_value_as_its_flag_spelling() {
    let checked = strict_errors(
        "extern --strict cc2 [-O<level>: string@[0 1 2 3 s fast], -I<dir>: path, ...files: path]",
        &["cc2 -O2 -Iinc a.c", "cc2 -O9 a.c", "cc2 -Ofast"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1, 0], "{checked:#?}");
}

#[test]
fn strict_reads_a_quoted_attached_value_as_the_program_gets_it() {
    let checked = strict_errors(
        r#"extern --strict tf [-var*: [k: string@[env region] "=" v: text], --target: string@[a b]]"#,
        &[
            r#"tf -var="env=prod" --target="a""#,
            r#"tf -var="zone=1""#,
            "tf --target='c'",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1, 1], "{checked:#?}");
}

#[test]
fn a_section_names_a_glued_flag_without_its_equals_sign() {
    let shelf = Shelf::of(
        r#"extern gcc2 [-std=: string@[c11 c17], --y]
           extern "gcc2 -std=c17" [--c17-only]"#,
    );
    assert_eq!(shelf.offered("gcc2 -std=c17 --⌶"), ["--c17-only", "--y"]);
    assert_eq!(shelf.offered("gcc2 -std=c11 --⌶"), ["--y"]);
}

#[test]
fn a_word_that_begins_as_a_negative_number_is_a_value() {
    let checked = strict_errors(
        r#"type slice = [("+" | "-")? start: int (":" (("-")? end: int)?)?]
           extern --strict choose [-f: string, ...choices: slice]"#,
        &["choose -3:-1", "choose -1 0:2", "choose -x"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 1], "{checked:#?}");
}

#[test]
fn options_first_offers_no_options_once_its_positional_is_given() {
    let shelf = Shelf::of(
        "@options-first
         extern gron [--ungron, --stream, target?: path]",
    );
    assert_eq!(shelf.offered("gron --⌶"), ["--stream", "--ungron"]);
    assert!(shelf.offered("gron data.json -⌶").is_empty());
}

#[test]
fn a_flag_may_have_other_spellings() {
    let declarations = "extern --strict lz [
            --screen-mode(-sm): string@[half full], --limit(-l --lim): int,
            --fixed-strings(-F -s --string-mode), --verbose(-v)
        ]";
    let checked = strict_errors(
        declarations,
        &[
            "lz -sm half --lim 3",
            "lz -s -v",
            "lz --string-mode",
            "lz -vF",
            "lz -sm quarter",
            "lz --strings",
            "lz -s --fixed-strings",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    // Every spelling is the one flag: given twice, it's repeated.
    assert_eq!(counts, [0, 0, 0, 0, 1, 1, 1], "{checked:#?}");
    let shelf = Shelf::of(declarations);
    assert_eq!(shelf.offered("lz -sm ⌶"), ["full", "half"]);
    assert_eq!(shelf.offered("lz --string⌶"), ["--string-mode"]);
    assert_eq!(shelf.offered("lz --fix⌶"), ["--fixed-strings"]);
}

#[test]
fn a_literal_that_is_no_word_is_read_wherever_it_is_written() {
    let checked = strict_errors(
        r#"const BASES = {size: "Size", name: "Name"}
           extern --strict sq [
               --embed*: ["0x" hex: string | id: int], --within: [("P" | "p") body: text],
               -s: [f: string@$BASES ("_")?], --host*: [("host" ":")? name: string]
           ]"#,
        &[
            "sq --embed 0xa0000d --embed 10",
            "sq --within PT10H",
            "sq -s size_",
            "sq --host host:a --host hostname",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 0, 0], "{checked:#?}");
}

#[test]
fn a_type_may_list_an_externs_parameters_for_a_spread() {
    let declarations = r#"type cliff-args = (--unreleased(-u), ...range: string@[v1..v2 v2..v3])
        extern --strict "gitc cliff" [...cliff-args]
        extern --strict gitc-cliff [...cliff-args]"#;
    let checked = strict_errors(
        declarations,
        &["gitc cliff -u v1..v2 v2..v3", "gitc-cliff -u bogus"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1], "{checked:#?}");
    assert_eq!(
        Shelf::of(declarations).offered("gitc-cliff ⌶"),
        ["v1..v2", "v2..v3"]
    );
    let (_, errors) = parse_source(
        "type args = (--x, ...rest: string)
         extern bad [--r: args]",
    );
    assert!(has_error(&errors, "invalid_sequence"), "{errors:?}");
}

#[test]
fn a_strict_declaration_takes_only_the_positionals_it_names() {
    let checked = strict_errors(
        r#"extern --strict ruff [(--all | rule: string)]
        extern --strict "shards install" [--frozen]
        extern --strict cococo [--x, ...args: any]
        extern --strict fresh [--safe, ...files: path]
        extern --strict fresh [(--cmd: string@[config grammar])]
        extern --strict "fresh --cmd config" [action: string@[show paths]]"#,
        &[
            "ruff --all E501",
            "ruff E501",
            "shards install --frozen extra",
            "shards install --frozen",
            "cococo --x anything -- --y",
            "fresh --cmd config",
        ],
    );
    assert_eq!(
        checked,
        [
            vec!["Extra positional argument.".to_owned()],
            vec![],
            vec!["Extra positional argument.".to_owned()],
            vec![],
            vec![],
            vec!["Missing required positional argument.".to_owned()],
        ]
    );
}

#[test]
fn a_quoted_spelling_among_parameters_is_a_flag() {
    let declarations = r#"extern --strict bazel ["--graph:factored", "--<sw: string@[no-tests with-x]>", target?: string]"#;
    let checked = strict_errors(
        declarations,
        &[
            "bazel --graph:factored //app",
            "bazel --no-tests //app",
            "bazel --other",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 1], "{checked:#?}");
    assert_eq!(
        Shelf::of(declarations).offered("bazel --g⌶"),
        ["--graph:factored"]
    );
}

#[test]
fn a_constant_that_answers_as_a_completer_says_how_its_values_match() {
    let declarations = r#"const LEVELS = {
            options: {case_sensitive: false}
            completions: {INFO: "Information", DEBUG: "Everything"}
        }
        const MODES = [fast safe]
        extern --strict log [--level: string@$LEVELS, --mode: string@$MODES]"#;
    let checked = strict_errors(
        declarations,
        &[
            "log --level info",
            "log --level Debug",
            "log --level trace",
            "log --mode FAST",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 1, 1], "{checked:#?}");
    assert_eq!(
        Shelf::of(declarations).offered("log --level ⌶"),
        ["DEBUG", "INFO"]
    );

    // Inside a word, the values are read as words in any case, so they end the text before them.
    let declarations = r#"const HEX = {options: {case_sensitive: false}, completions: {"0x": ""}}
        const UNITS = {options: {case_sensitive: false}, completions: {Gi: "", KiB: "", Ki: ""}}
        extern --strict hx [
            --skip: [p: string@$HEX n: text] | [(n: int | f: float) u: string@$UNITS]
        ]"#;
    let checked = strict_errors(
        declarations,
        &[
            "hx --skip 0X1f",
            "hx --skip 10gi",
            "hx --skip 1.5Gi",
            "hx --skip 10",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 0, 1], "{checked:#?}");
    let shelf = Shelf::of(declarations);
    assert_eq!(shelf.offered("hx --skip 4k⌶"), ["Ki", "KiB"]);
    assert_eq!(shelf.offered("hx --skip 10G⌶"), ["Gi"]);
}

#[test]
fn a_spelling_that_ends_in_an_equals_sign_takes_its_value_attached() {
    let declarations = r#"extern --strict swipl [
        --on-error(--on_error)=: string@[print halt], "--mm:": string@[orc arc], file?: path
    ]"#;
    let checked = strict_errors(
        declarations,
        &[
            "swipl --on-error=halt",
            "swipl --on_error=halt",
            "swipl --mm:orc a.pl",
            "swipl --on-error=bogus",
            "swipl --on-error halt",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(&counts[..4], [0, 0, 0, 1], "{checked:#?}");
    assert!(counts[4] > 0, "{checked:#?}");
    let shelf = Shelf::of(declarations);
    assert_eq!(shelf.offered("swipl --on_error=⌶"), ["halt", "print"]);
    assert_eq!(shelf.offered("swipl --mm:⌶"), ["arc", "orc"]);
    let (_, errors) = parse_source("extern bad [--seed=<n>: int]");
    assert!(has_error(&errors, "invalid_sequence"), "{errors:?}");
    // A hole that names the flag comes before the `=`.
    let checked = strict_errors(
        r#"extern --strict premake ["--<opt: string@[os cc]>="*: string@[linux gcc]]"#,
        &[
            "premake --os=linux --cc=gcc",
            "premake --os=bsd",
            "premake --os linux",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(&counts[..2], [0, 1], "{checked:#?}");
    assert!(counts[2] > 0, "{checked:#?}");
}

/// A `|` between types makes one type that is either, in a `def` as in an extern; a closure's
/// parameters still end at theirs.
#[test]
fn a_pipe_between_types_makes_a_union_in_a_def_too() {
    let es = parse_ok(
        "def baz [] { [] }
         def foo [bar: int | string@baz, ...more: int | bool] {}
         let f = {|x: int, y: string| $x }",
    );
    let signature = decl(&es, "foo").signature();
    let [bar] = signature.required_positional.as_slice() else {
        panic!("{:?}", signature.required_positional)
    };
    assert_eq!(
        bar.shape,
        SyntaxShape::OneOf(vec![SyntaxShape::Int, SyntaxShape::String])
    );
    assert!(bar.completion.is_some());
    assert_eq!(
        signature.rest_positional.map(|rest| rest.shape),
        Some(SyntaxShape::OneOf(vec![
            SyntaxShape::Int,
            SyntaxShape::Boolean
        ]))
    );
}

#[test]
fn help_shows_a_value_glued_to_a_long_flag() {
    let es = parse_ok("extern gt [--font-size=: int, -I<dir>: directory, --quiet]");
    let named: Vec<_> = (decl(&es, "gt").signature().named.iter())
        .map(|flag| (flag.long.clone(), flag.arg.clone()))
        .collect();
    assert!(
        named.contains(&("font-size".to_owned(), Some(SyntaxShape::Int))),
        "{named:?}"
    );
    assert!(named.contains(&("quiet".to_owned(), None)), "{named:?}");
}

#[test]
fn a_default_value_reads_as_in_a_signature() {
    let checked = strict_errors(
        "extern --strict tool [--jobs = 4, target = main]
        const props = {lightness: \"CIE L*\", hue: \"hue\"}
        extern --strict \"pastel set\" [property: string@$props, value: number]",
        &[
            "tool --jobs 8",
            "tool",
            "pastel set hue 0.5",
            "pastel set bogus 1",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 0, 1], "{checked:#?}");
}

#[test]
fn a_provider_named_without_a_column_keeps_its_rows() {
    let shelf = Shelf::of(
        "@refresh 5min
        def bins [] { [[value]; [a] [b]] }
        def targets []: nothing -> table<name: string> { [] }
        extern t [--bin: string@bins, target?: string@targets]",
    )
    .table("bins", &["value"], &[&["app"], &["cli"]])
    .table("targets", &["name"], &[&["x86"], &["arm"]]);
    assert_eq!(shelf.offered("t --bin ⌶"), ["app", "cli"]);
    assert_eq!(shelf.offered("t ⌶"), ["arm", "x86"]);
}

#[test]
fn a_positional_after_a_rest_takes_the_last_words() {
    let declarations =
        "extern --strict ouch [(...inputs: path)+, output: string@[out.zip out.tar.gz], -v]";
    let checked = strict_errors(
        declarations,
        &[
            "ouch a.txt b.txt out.zip",
            "ouch a.txt -v out.zip",
            "ouch out.zip",
            "ouch a.txt b.txt c.txt",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 1, 1], "{checked:#?}");
    assert_eq!(
        Shelf::of(declarations).offered("ouch a.txt b.txt o⌶"),
        ["out.tar.gz", "out.zip"]
    );
}

#[test]
fn an_alternative_that_claims_a_word_and_fails_leaves_it_to_the_others() {
    let checked = strict_errors(
        r#"type target = ["//" package: string ":" name: string] | string
        const UNITS = {options: {case_sensitive: false}, completions: {KiB: "", MiB: ""}}
        extern --strict bz [target: target, --size: [n: int unit: string@$UNITS]]"#,
        &[
            "bz //app:main",
            "bz //x",
            "bz x --size 4kib",
            "bz x --size 4kb",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 0, 1], "{checked:#?}");
}

#[test]
fn text_reads_on_to_where_the_rest_of_the_word_reads() {
    let declarations = r#"const K = {options: {case_sensitive: false}, completions: {limit: ""}}
        extern --strict q [
            query: [text (" " string@$K.value(value: limit) " " n: int)?]
            --to: [host: string (":" port: int)?]
        ]"#;
    let checked = strict_errors(
        declarations,
        &[
            "q 'size > 1 LIMIT 5'",
            "q 'size > 1'",
            "q 'size limit x'",
            "q x --to web:22",
            "q x --to web:http",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    // Text stops before ` limit`, which the `limit` part then doesn't read.
    assert_eq!(counts, [0, 0, 1, 0, 1], "{checked:#?}");
    assert_eq!(
        Shelf::of(declarations).offered_parsed("q 'size > 1 li⌶"),
        ["limit"]
    );
}

#[test]
fn each_place_a_type_is_written_joins_on_its_own() {
    let shelf = Shelf::of(
        r#"const KV = [[param value]; [tls "true"] [tls "false"] [journal "yes"]]
        type kv = [param: string@$KV.param "=" value: string@$KV.value]
        extern mg [uri: ["mongodb://" host: string "/?" kv ("&" kv)*]]"#,
    );
    assert_eq!(shelf.offered("mg mongodb://h/?tls=⌶"), ["false", "true"]);
    assert_eq!(shelf.offered("mg mongodb://h/?tls=true&journal=⌶"), ["yes"]);
    assert_eq!(
        shelf.offered("mg mongodb://h/?tls=true&⌶"),
        ["journal", "tls"]
    );
}

#[test]
fn a_flag_may_be_negated_by_any_prefix() {
    let declarations = "extern --strict bazel [--[no]home_rc, --[no-]color]";
    let checked = strict_errors(
        declarations,
        &["bazel --nohome_rc --no-color", "bazel --no-home_rc"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 1], "{checked:#?}");
    assert_eq!(
        Shelf::of(declarations).offered("bazel --no⌶"),
        ["--no-color", "--nohome_rc"]
    );
}

#[test]
fn a_group_of_one_in_a_spread_type_is_required() {
    let checked = strict_errors(
        "type target = ((--target: string))
        extern --strict build [...target, --verbose]",
        &["build --verbose", "build --target x"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [1, 0], "{checked:#?}");
}

#[test]
fn an_unknown_option_is_reported_as_written() {
    let checked = strict_errors(
        "extern --strict find [-name: string, -print, -x]
         extern --strict erlc [+warn_all, ...files: path]",
        &[
            "find -nope",
            "find -xq",
            "erlc +bogus a.erl",
            "erlc +5 a.erl",
        ],
    );
    assert_eq!(
        checked,
        [
            vec!["The `find` command doesn't have flag `-nope`.".to_owned()],
            vec!["The `find` command doesn't have flag `-q`.".to_owned()],
            vec!["The `erlc` command doesn't have flag `+bogus`.".to_owned()],
            vec![],
        ]
    );
}

#[test]
fn a_call_that_opens_a_strict_section_is_checked() {
    let checked = strict_errors(
        r#"extern lnav [-m, file?: path]
        extern --strict "lnav -m instances list" [--all]"#,
        &[
            "lnav -m instances list --zzz",
            "lnav -m instances list --all",
        ],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [1, 0], "{checked:#?}");
}

#[test]
fn a_rest_repeated_once_or_more_needs_a_word() {
    let checked = strict_errors(
        "extern --strict rargs [-e, (...cmd: string@command)+]
         extern --strict grex [(...inputs: string)+]",
        &["rargs -e", "rargs -e jq -r .foo", "grex", "grex a b"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [1, 0, 1, 0], "{checked:#?}");
}

/// A word's parts never list parameters, whether its type does so itself, through a choice, or
/// through a type declared further on; a recursive grammar of words names its holes instead.
#[test]
fn a_word_reaches_no_parameters_through_a_choice_or_a_later_type() {
    for source in [
        "type opt = (-x | -y: int)
         type term = [\"!\" opt] | opt
         type expr = [term (\",\" term)*]",
        "type expr = [term (\",\" term)*]
         type term = [\"!\"] | opt
         type opt = (-x | -y: int)",
    ] {
        let (_, errors) = parse_source(source);
        assert!(
            has_error(&errors, "invalid_sequence"),
            "{source}: {errors:?}"
        );
    }
    let shelf = Shelf::of(
        "type expr = (term: term ((-o | -a)? term: term)*)
         type term = (\"!\" term: term | \"(\" expr: expr \")\" | -x | -name: glob)
         extern --strict search [...expr: expr]",
    );
    assert_eq!(shelf.offered("search -x -⌶"), ["-a", "-name", "-o", "-x"]);
    assert_eq!(
        shelf.offered("search ( -x ⌶"),
        ["!", "(", ")", "-a", "-name", "-o", "-x"]
    );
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
    let descriptions: Vec<&str> = (body(&es, "foo").iter())
        .map(|e| e.description.as_str())
        .collect();
    assert_eq!(descriptions, ["Flag a\nmore about a", "Flag b"]);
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
    let mut offered: Vec<(String, Option<String>)> = (shelf.answer("calc 2 ⌶").0.offers())
        .map(|(_, o)| (o.value.clone(), o.description.clone()))
        .collect();
    offered.sort();
    assert_eq!(
        offered,
        [
            ("/".to_owned(), Some("Divide".to_owned())),
            ("x".to_owned(), Some("Multiply".to_owned()))
        ]
    );
}

/// Where a command's flags have names (`-csv`), a word with one dash is one flag: `-stats` is no
/// `-s` with `tats` glued to it. Letters still cluster where no flag has a name.
#[test]
fn a_command_that_names_its_flags_does_not_cluster_them() {
    let checked = strict_errors(
        "extern --strict duck [-csv, -s: string, -c: string]
         extern --strict tarr [-c, -v, -f: path]",
        &[
            "duck -stats",
            "duck -s x -csv",
            "tarr -cvf a.tar",
            "tarr -cvfa.tar",
        ],
    );
    assert_eq!(
        checked,
        [
            vec!["The `duck` command doesn't have flag `-stats`.".to_owned()],
            vec![],
            vec![],
            vec![],
        ]
    );
}

/// Text reads on past a literal that what follows it there doesn't follow, though the literal is
/// written again elsewhere before what does: ` depth` of `a depth` is text, as only `by` follows
/// the space after it.
#[test]
fn text_reads_on_by_what_follows_a_literal_where_it_is_written() {
    let checked = strict_errors(
        r#"extern --strict t [query: [r: text (" " string@[by] " " g: string@[size] (" " h: string@[depth])*)?]]"#,
        &["t 'a depth'", "t 'a by size depth'", "t 'a by size'"],
    );
    let counts: Vec<usize> = checked.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 0], "{checked:#?}");
}
