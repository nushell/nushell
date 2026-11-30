//! Evidence bridge for the experimental greenfield `Readings`/`Wants` API.
//! Run via `run-greenfield.sh`; this does not install or evaluate a spec.

use nu_parser::{Readings, Wants, parse, wants_at};
use nu_protocol::{
    Completion, DeclId, Param, PipelineData, Signature, Slot, Span, SyntaxShape, Type, Value,
    ast::{Expr, ExternalArgument, RecordItem},
    debugger::WithoutDebug,
    engine::{EngineState, Stack, StateWorkingSet},
};

fn read_native_module(ws: &mut StateWorkingSet<'_>) -> DeclId {
    parse(ws, None, include_bytes!("native-publish.nu"), false);
    assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
    let owner = ws.find_module(b"original").expect("parsed module");
    let decl = ws.get_module(owner).decls[b"publish".as_slice()];
    assert_eq!(ws.find_decl(b"publish"), Some(decl));
    decl
}

#[test]
fn export_native_signature_inventory() {
    let Some(path) = std::env::var_os("NU_COMPLETION_SIGNATURE_EXPORT") else {
        return;
    };
    let engine = nu_cmd_lang::create_default_context();
    let mut ws = StateWorkingSet::new(&engine);
    let decl = read_native_module(&mut ws);
    let signature = ws.get_signature_shared(decl);
    let argument = signature.get_positional(0).expect("typed positional");
    let SyntaxShape::Record(fields) = &argument.shape else {
        panic!("expected a typed record");
    };
    let mut columns = vec!["signature-v1".to_owned(), signature.name.clone()];
    columns.extend(fields.iter().filter_map(|(field, shape)| {
        (*shape == SyntaxShape::String).then(|| format!("{}.{}", argument.name, field))
    }));
    std::fs::write(path, columns.join("\t")).expect("write native signature fixture");
}

#[derive(Debug, PartialEq)]
struct Word {
    raw: String,
    span: Span,
    literal: Option<String>,
    // An immutable expansion can contribute facts but has no editable argv spans.
    spread: Option<Vec<String>>,
}

fn literal(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::String(value) => Some(value),
        // Externals can parse bare words as GlobPattern even when there is
        // nothing to expand. This probe admits only a small literal alphabet.
        Expr::GlobPattern(value, false)
            if !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte)) =>
        {
            Some(value)
        }
        _ => None,
    }
}

fn constant_words(ws: &StateWorkingSet<'_>, expr: &Expr) -> Option<Vec<String>> {
    let Expr::Var(var) = expr else {
        if let Expr::FullCellPath(path) = expr
            && path.tail.is_empty()
        {
            return constant_words(ws, &path.head.expr);
        }
        return None;
    };
    let Value::List { vals, .. } = ws.get_constant(*var).ok()? else {
        return None;
    };
    if vals.len() > 64 {
        return None;
    }
    vals.iter()
        .map(|value| match value {
            Value::String { val, .. } if val.len() <= 128 => Some(val.clone()),
            _ => None,
        })
        .collect()
}

/// Only witnesses from the original reading have root edit ranges here.
/// In a repaired reading `as_written` alone is not an edit inverse.
fn external_site(source: &str, cursor: usize, name: &str) -> Option<(usize, Vec<Word>)> {
    let engine = nu_cmd_lang::create_default_context();
    let mut ws = StateWorkingSet::new(&engine);
    let offset = ws.next_span_start();
    let block = parse(&mut ws, None, source.as_bytes(), true);
    let readings = Readings::new(&mut ws, block, offset + cursor);
    let site = readings.site(&ws);
    let Wants::External { call, index } = site.wants else {
        return None;
    };
    let Expr::ExternalCall(head, args) = &call.expr else {
        return None;
    };
    if site.start != offset || literal(&head.expr) != Some(name) {
        return None;
    }
    assert_eq!(readings.as_written(site.at - site.start), cursor);
    let words = args
        .iter()
        .map(|arg| {
            let expr = arg.expr();
            let span = Span::new(expr.span.start - offset, expr.span.end - offset);
            let raw = source.get(span.start..span.end)?.into();
            Some(Word {
                raw,
                span,
                literal: match arg {
                    ExternalArgument::Regular(expr) => literal(&expr.expr).map(str::to_owned),
                    ExternalArgument::Spread(_) => None,
                },
                spread: match arg {
                    ExternalArgument::Spread(expr) => constant_words(&ws, &expr.expr),
                    ExternalArgument::Regular(_) => None,
                },
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some((index, words))
}

#[test]
fn ssh_site_preserves_the_suffix_and_reparses_the_lifted_edit() {
    let source = "^ssh web 'cat my --number' | ^local suffix";
    let start = source.find("my").unwrap();
    let (index, before) = external_site(source, start + 2, "ssh").unwrap();
    assert_eq!(index, 1);
    assert_eq!(before.len(), 2, "the pipeline is not part of SSH argv");
    assert_eq!(before[0].literal.as_deref(), Some("web"));
    assert_eq!(before[1].literal.as_deref(), Some("cat my --number"));
    assert_eq!(before[1].raw, "'cat my --number'");

    // Proof for the single-quoted literal lens only, not a shell serializer.
    let insertion = r"my\ notes.txt";
    let mut edited = source.to_owned();
    edited.replace_range(start..start + 2, insertion);
    let (after_index, after) = external_site(&edited, start + insertion.len(), "ssh").unwrap();
    assert_eq!(index, after_index);
    assert_eq!(after[0], before[0]);
    assert_eq!(
        after[1].literal.as_deref(),
        Some(r"cat my\ notes.txt --number")
    );
    assert_eq!(&edited[after[1].span.end..], &source[before[1].span.end..]);
}

#[test]
fn ssh_opaque_interpolation_never_becomes_a_literal() {
    let source = "^ssh web $\"cat (1 + 2) my\"";
    let cursor = source.find("my").unwrap() + 1;
    if let Some((index, words)) = external_site(source, cursor, "ssh") {
        assert_eq!(index, 1);
        assert_eq!(words[index].literal, None);
    }
}

#[test]
fn ssh_join_keeps_synthetic_spaces_out_of_the_root_edit() {
    let source = "^ssh web cat my | ^local suffix";
    let start = source.find("my").unwrap();
    let (index, before) = external_site(source, start + 2, "ssh").unwrap();
    assert_eq!(index, 2);
    let join = |words: &[Word]| {
        words[1..]
            .iter()
            .map(|word| word.literal.as_deref().unwrap())
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(join(&before), "cat my");
    let lift = |start: usize, end: usize| {
        let mut next = 0;
        before[1..].iter().find_map(|word| {
            let length = word.literal.as_ref()?.len();
            let base = next;
            next += length + 1;
            // The +1 separator is synthetic. This fixture edits one complete
            // unquoted word; it never claims the separator.
            (start == base && end == base + length).then_some(word.span)
        })
    };
    assert_eq!(lift(4, 6), Some(before[index].span));
    assert_eq!(lift(3, 6), None, "a synthetic separator is not editable");
    assert_eq!(lift(0, 6), None, "one edit cannot cross argv atoms");
    let mut edited = source.to_owned();
    let insert = r"'my\ notes.txt'";
    let span = lift(4, 6).unwrap();
    edited.replace_range(span.start..span.end, insert);
    let (_, after) = external_site(&edited, start + insert.len() - 1, "ssh").unwrap();
    assert_eq!(before[..index], after[..index]);
    assert_eq!(join(&after), r"cat my\ notes.txt");
    assert_eq!(
        &edited[after[index].span.end..],
        &source[before[index].span.end..]
    );
}

#[test]
fn static_spreads_supply_argv_facts_without_owning_the_edit() {
    // A Nu wrapper can reuse a const option bundle. The namespace selects the
    // release inventory even though its flag and operand share one AST origin.
    fn release_site(source: &str, point: usize) -> Option<(Span, &'static str)> {
        let (active, words) = external_site(source, point, "helm")?;
        let mut argv = Vec::new();
        let mut active_index = None;
        for (index, word) in words.iter().enumerate() {
            if let Some(literal) = &word.literal {
                if index == active {
                    active_index = Some(argv.len());
                }
                argv.push(literal.as_str());
            } else {
                argv.extend(word.spread.as_ref()?.iter().map(String::as_str));
            }
        }
        if active_index? != 3 {
            return None;
        }
        let release = match argv.as_slice() {
            ["--namespace", "staging", "upgrade", prefix, "./chart"]
                if "notes-staging".starts_with(prefix) =>
            {
                "notes-staging"
            }
            ["--namespace", "production", "upgrade", prefix, "./chart"]
                if "notes-production".starts_with(prefix) =>
            {
                "notes-production"
            }
            _ => return None,
        };
        Some((words[active].span, release))
    }

    let source = "const scope = ['--namespace' staging]\n^helm ...$scope upgrade no './chart' | ^local suffix";
    let start = source.find(" no ").unwrap() + 1;
    let (span, release) = release_site(source, start + 1).unwrap();
    assert_eq!(span, Span::new(start, start + 2));
    assert_eq!(release, "notes-staging");
    let mut edited = source.to_owned();
    edited.replace_range(span.start..span.end, release);
    let (after, same_release) = release_site(&edited, start + 1).unwrap();
    assert_eq!(same_release, release);
    assert_eq!(&edited[..after.start], &source[..span.start]);
    assert_eq!(&edited[after.end..], &source[span.end..]);

    let production = source.replace("staging", "production");
    let point = production.find(" no ").unwrap() + 2;
    assert_eq!(
        release_site(&production, point).unwrap().1,
        "notes-production"
    );

    let runtime = source.replacen("const", "let", 1);
    let point = runtime.find(" no ").unwrap() + 2;
    let (active, words) = external_site(&runtime, point, "helm").unwrap();
    assert_eq!(active, 2);
    assert!(words[0].spread.is_none());
    assert_eq!(release_site(&runtime, point), None);
    assert_eq!(
        release_site(source, source.find("$scope").unwrap() + 2),
        None
    );

    let command = "^helm ...$scope upgrade no './chart'";
    let scoped_cases = [
        (
            format!("def deploy [] {{\n  const scope = ['--namespace' staging]\n  {command}\n}}"),
            Some("notes-staging"),
        ),
        (
            format!("const scope = ['--namespace' production]\ndo {{ {command} }}"),
            Some("notes-production"),
        ),
        (
            format!("const scope = ['--namespace' staging]\n[dev qa] | each {{|name| {command} }}"),
            Some("notes-staging"),
        ),
        (
            format!(
                "const scope = ['--namespace' staging]\ndef deploy [scope: list<string>] {{ {command} }}"
            ),
            None,
        ),
        (
            format!(
                "[staging production] | each {{|name| let scope = ['--namespace' $name]; {command} }}"
            ),
            None,
        ),
    ];
    for (script, expected) in scoped_cases {
        let start = script.find(" no ").unwrap() + 1;
        let (active, words) =
            external_site(&script, start + 1, "helm").expect("external call site");
        assert_eq!(words[active].span, Span::new(start, start + 2));
        assert_eq!(
            release_site(&script, start + 1),
            expected.map(|release| (Span::new(start, start + 2), release)),
            "{script}"
        );
        assert_eq!(words[0].spread.is_some(), expected.is_some());
    }
}

#[test]
fn native_record_site_keeps_the_decl_and_shape() {
    let engine = EngineState::new();
    let mut ws = StateWorkingSet::new(&engine);
    let signature = Signature::build("publish").required(
        "target",
        SyntaxShape::Record([("format", SyntaxShape::String)].into()),
        "",
    );
    let decl = ws.add_decl(signature.predeclare());
    let source = "publish {format: js}";
    let cursor = source.find("js").unwrap() + 1;
    let offset = ws.next_span_start();
    let block = parse(&mut ws, None, source.as_bytes(), true);
    let readings = Readings::new(&mut ws, block, offset + cursor);
    let site = readings.site(&ws);
    let record = site.record.expect("record is visible at the field site");
    assert_eq!(record.value_of, Some(0));
    let depth = site
        .path
        .iter()
        .position(|(_, expr)| std::ptr::eq(*expr, record.record))
        .expect("record has a role path");
    assert_eq!(
        site.declared_type(&ws, depth),
        Some(Type::Record([("format", Type::String)].into()))
    );
    assert!(
        site.path
            .iter()
            .any(|(_, expr)| { matches!(&expr.expr, Expr::Call(call) if call.decl_id == decl) })
    );
}

#[derive(Debug, PartialEq)]
struct NativeBinding {
    slot: Slot,
    field: String,
    choices: Vec<String>,
}

/// The module loader supplies the owning declaration. The artifact may check
/// its name and signature, but it cannot select a declaration by name.
#[derive(Default)]
struct NativeOverlay(Option<NativeBinding>);

impl NativeOverlay {
    fn attach(
        &mut self,
        ws: &StateWorkingSet<'_>,
        decl: DeclId,
        artifact: &str,
    ) -> Result<(), &'static str> {
        if artifact.len() > 16_384 {
            return Err("native artifact exceeds fixture limit");
        }
        let columns = artifact
            .strip_suffix('\n')
            .unwrap_or(artifact)
            .split('\t')
            .collect::<Vec<_>>();
        let ["native-v1", "native", command, address, choices @ ..] = columns.as_slice() else {
            return Err("invalid native artifact");
        };
        let (param, field) = address.split_once('.').ok_or("expected parameter.field")?;
        let signature = ws.get_signature_shared(decl);
        if signature.name != *command {
            return Err("artifact command does not match owning declaration");
        }
        let (index, parameter) = (0..)
            .map_while(|i| signature.get_positional(i).map(|p| (i, p)))
            .find(|(_, parameter)| parameter.name == param)
            .ok_or("unknown positional")?;
        let SyntaxShape::Record(fields) = &parameter.shape else {
            return Err("expected record positional");
        };
        if !fields
            .iter()
            .any(|(k, ty)| k.as_str() == field && *ty == SyntaxShape::String)
        {
            return Err("unknown string field");
        }
        if choices.len() > 64
            || choices.iter().any(|word| {
                word.is_empty()
                    || word.len() > 128
                    || !word
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            })
        {
            return Err("invalid words domain");
        }
        self.0 = Some(NativeBinding {
            slot: Slot {
                decl,
                param: Param::Positional(index),
            },
            field: field.to_owned(),
            choices: choices.iter().map(|word| (*word).to_owned()).collect(),
        });
        Ok(())
    }

    fn detach(&mut self) {
        self.0 = None;
    }

    fn binding(&self, slot: Slot) -> Option<&NativeBinding> {
        self.0.as_ref().filter(|binding| binding.slot == slot)
    }
}

fn compiled_native_fixture() -> String {
    let path =
        std::env::var_os("NU_COMPLETION_NATIVE_FIXTURE").expect("compiled native fixture path");
    std::fs::read_to_string(path).expect("read compiled native fixture")
}

/// Locate a unique literal field under the cursor, without assuming that a
/// dynamic key or spread cannot contribute another occurrence.
fn literal_field_span(expr: &Expr, field: &str, point: usize) -> Option<Span> {
    let items = match expr {
        Expr::Record(items) => items,
        Expr::FullCellPath(path) if path.tail.is_empty() => {
            return literal_field_span(&path.head.expr, field, point);
        }
        _ => return None,
    };
    let mut matching = None;
    for item in items {
        let RecordItem::Pair(key, value) = item else {
            return None;
        };
        if literal(&key.expr)? == field && matching.replace(value.span).is_some() {
            return None;
        }
    }
    matching.filter(|span| span.start <= point && point < span.end)
}

#[test]
fn native_overlay_follows_the_decl_through_alias_but_not_external_homonym() {
    let artifact = compiled_native_fixture();
    let engine = nu_cmd_lang::create_default_context();
    let mut ws = StateWorkingSet::new(&engine);
    let decl = read_native_module(&mut ws);
    let sig = ws.get_signature_shared(decl);
    let index = 0;
    let bound_slot = Slot {
        decl,
        param: Param::Positional(index),
    };

    let mut metadata = NativeOverlay::default();
    for (source, attached, expected) in [
        ("publish {name: test, format: js}", true, Some("json")),
        ("pub {name: test, format: js}", true, Some("json")),
        ("^publish {name: test, format: js}", true, None),
        ("publish {format: json, name: js}", true, None),
        ("publish {format: yaml, name: test, format: js}", true, None),
        ("pub {name: test, format: js}", false, None),
        ("publish {name: test, format: toml}", true, None),
    ] {
        if attached {
            metadata.attach(&ws, decl, &artifact).unwrap();
        } else {
            metadata.detach();
        }
        let token = if source.ends_with("toml}") {
            "toml"
        } else {
            "js"
        };
        let offset = ws.next_span_start();
        let point = offset + source.rfind(token).unwrap() + token.len() - 1;
        let block = parse(&mut ws, None, source.as_bytes(), true);
        let readings = Readings::new(&mut ws, block.clone(), point);
        let site = readings.site(&ws);
        let domain = (|| {
            let binding = metadata.binding(site.in_call(&ws)?.slot?)?;
            if binding.slot != bound_slot {
                return None;
            }
            // Readings uses the prefix for a mid-token record field. Look
            // up the editable occurrence independently in the real buffer.
            let original = wants_at(&ws, &block, point);
            let call = original.in_call(&ws)?;
            if call.slot? != bound_slot || original.start != offset {
                return None;
            }
            let arg = call.call.positional_iter().nth(index)?;
            let span = literal_field_span(&arg.expr, &binding.field, point)?;
            let typed = std::str::from_utf8(ws.get_span_contents(span)).ok()?;
            binding
                .choices
                .iter()
                .map(String::as_str)
                .find(|word| word.starts_with(typed))
                .map(|word| (span, word))
        })();
        assert_eq!(
            domain.map(|(_, choice)| choice),
            expected,
            "{source}: {:?}",
            site.wants
        );
        if let Some((span, choice)) = domain {
            let mut edited = source.to_owned();
            edited.replace_range(span.start - offset..span.end - offset, choice);
            assert_eq!(edited, source.replace("format: js", "format: json"));
            let edited_offset = ws.next_span_start();
            let parsed = parse(&mut ws, None, edited.as_bytes(), true);
            let edited_site = wants_at(&ws, &parsed, edited_offset + edited.find(choice).unwrap());
            assert_eq!(
                edited_site.in_call(&ws).and_then(|c| c.slot),
                Some(bound_slot)
            );
        }
        assert_eq!(
            ws.get_signature_shared(decl)
                .get_positional(0)
                .unwrap()
                .shape,
            sig.get_positional(0).unwrap().shape
        );
    }

    // Import a byte-identical signature from a different module. The live
    // native call now resolves to the new DeclId, not the artifact's owner.
    let mut ws = StateWorkingSet::new(&engine);
    let decl = read_native_module(&mut ws);
    let bound_slot = Slot {
        decl,
        param: Param::Positional(0),
    };
    let other = ws.find_module(b"other").expect("parsed homonymous module");
    let other_decl = ws.get_module(other).decls[b"publish".as_slice()];
    assert_ne!(other_decl, decl);
    metadata.attach(&ws, decl, &artifact).unwrap();
    parse(&mut ws, None, b"use other publish", false);
    assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
    let source = "publish {name: test, format: js}";
    let offset = ws.next_span_start();
    let block = parse(&mut ws, None, source.as_bytes(), false);
    assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
    let site = wants_at(&ws, &block, offset + source.find("js").unwrap() + 1);
    let slot = site.in_call(&ws).and_then(|call| call.slot).unwrap();
    assert_eq!(slot.decl, other_decl);
    assert!(metadata.binding(slot).is_none());
    assert!(metadata.binding(bound_slot).is_some());
}

#[test]
fn native_scope_change_invalidates_intents_even_when_the_original_decl_returns() {
    let artifact = compiled_native_fixture();
    let mut engine = nu_cmd_lang::create_default_context();
    let mut ws = StateWorkingSet::new(&engine);
    let original = read_native_module(&mut ws);
    let other = ws.find_module(b"other").expect("parsed homonymous module");
    let shadow = ws.get_module(other).decls[b"publish".as_slice()];
    let mut registry = NativeOverlay::default();
    registry.attach(&ws, original, &artifact).unwrap();
    engine.merge_delta(ws.render()).unwrap();

    fn current_slot(engine: &EngineState) -> Slot {
        let mut ws = StateWorkingSet::new(engine);
        let source = "publish {name: test, format: js}";
        let point = ws.next_span_start() + source.find("js").unwrap() + 1;
        let block = parse(&mut ws, None, source.as_bytes(), false);
        assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
        wants_at(&ws, &block, point)
            .in_call(&ws)
            .unwrap()
            .slot
            .unwrap()
    }

    // The fixture host records successful scope commits. It does not infer
    // metadata ownership from the overlay's display name or command spelling.
    fn commit_scope(engine: &mut EngineState, generation: &mut u64, source: &[u8]) -> bool {
        let mut staged = engine.clone();
        let mut ws = StateWorkingSet::new(&staged);
        parse(&mut ws, None, source, false);
        if !ws.parse_errors.is_empty() {
            return false;
        }
        let delta = ws.render();
        if staged.merge_delta(delta).is_err() {
            return false;
        }
        *engine = staged;
        *generation += 1;
        true
    }

    let mut generation = 0;
    let first = (generation, current_slot(&engine));
    let accepts = |intent: (u64, Slot), generation, engine: &EngineState| {
        if intent.0 != generation {
            return false;
        }
        let slot = current_slot(engine);
        intent == (generation, slot) && registry.binding(slot).is_some()
    };
    // The worker can return data, not publish a completion. Only the host
    // can turn a reply for the current scope and declaration into an intent.
    let publish = |ticket: (u64, Slot), candidate: &str, generation, engine: &EngineState| {
        if !accepts(ticket, generation, engine) {
            return None;
        }
        let binding = registry.binding(ticket.1)?;
        if !binding.choices.iter().any(|word| word == candidate) {
            return None;
        }
        let source = "publish {name: test, format: js}";
        let mut ws = StateWorkingSet::new(engine);
        let offset = ws.next_span_start();
        let point = offset + source.find("js")? + 1;
        let block = parse(&mut ws, None, source.as_bytes(), false);
        if !ws.parse_errors.is_empty() {
            return None;
        }
        let site = wants_at(&ws, &block, point);
        let call = site.in_call(&ws)?;
        if call.slot? != ticket.1 {
            return None;
        }
        let arg = call.call.positional_iter().next()?;
        let span = literal_field_span(&arg.expr, &binding.field, point)?;
        let start = span.start.checked_sub(offset)?;
        let end = span.end.checked_sub(offset)?;
        if !candidate.starts_with(source.get(start..end)?) {
            return None;
        }
        let mut edited = source.to_owned();
        edited.replace_range(start..end, candidate);
        let edited_offset = ws.next_span_start();
        let block = parse(&mut ws, None, edited.as_bytes(), false);
        if !ws.parse_errors.is_empty() {
            return None;
        }
        let edited_point = edited_offset + start + 1;
        let site = wants_at(&ws, &block, edited_point);
        let call = site.in_call(&ws)?;
        let arg = call.call.positional_iter().next()?;
        let field = literal_field_span(&arg.expr, &binding.field, edited_point)?;
        if call.slot? != ticket.1
            || field.start != edited_offset + start
            || field.end != edited_offset + start + candidate.len()
            || ws.get_span_contents(field) != candidate.as_bytes()
        {
            return None;
        }
        Some((ticket, edited))
    };
    assert_eq!(first.1.decl, original);
    let displayed = publish(first, "json", generation, &engine).unwrap();
    assert!(publish(first, "yaml", generation, &engine).is_none());
    assert!(publish(first, "toml", generation, &engine).is_none());
    let (dispatch, requests) = std::sync::mpsc::channel();
    let (started, ready) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let (reply, inbox) = std::sync::mpsc::channel();
    let timeout = std::time::Duration::from_secs(10);
    let worker = std::thread::spawn(move || {
        let old_ticket = requests.recv_timeout(timeout).unwrap();
        let old_reply = (old_ticket, "json");
        started.send(()).unwrap();
        wait.recv_timeout(timeout).unwrap();
        reply.send(old_reply).unwrap();
        let fresh_ticket = requests.recv_timeout(timeout).unwrap();
        reply.send((fresh_ticket, "json")).unwrap();
    });
    dispatch.send(first).unwrap();
    ready.recv_timeout(timeout).unwrap();
    // A valid scope mutation followed by a parse failure must not leak the
    // shadowing declaration or rotate the snapshot for a valid old intent.
    assert!(!commit_scope(
        &mut engine,
        &mut generation,
        b"overlay use other\nlet broken =",
    ));
    assert_eq!(generation, first.0);
    assert!(accepts(first, generation, &engine));
    assert!(commit_scope(
        &mut engine,
        &mut generation,
        b"overlay use other"
    ));
    assert_eq!(current_slot(&engine).decl, shadow);
    assert!(!accepts(
        (generation, current_slot(&engine)),
        generation,
        &engine
    ));
    assert!(commit_scope(
        &mut engine,
        &mut generation,
        b"overlay hide other"
    ));
    let restored = current_slot(&engine);
    assert_eq!(restored, first.1);
    assert!(matches!(
        inbox.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    release.send(()).unwrap();
    let (ticket, candidate) = inbox.recv_timeout(timeout).unwrap();
    assert!(publish(ticket, candidate, generation, &engine).is_none());
    assert!(!accepts(displayed.0, generation, &engine));
    dispatch.send((generation, restored)).unwrap();
    let (ticket, candidate) = inbox.recv_timeout(timeout).unwrap();
    worker.join().unwrap();
    let fresh = publish(ticket, candidate, generation, &engine).unwrap();
    assert!(accepts(fresh.0, generation, &engine));
    assert_eq!(fresh.1, "publish {name: test, format: json}");

    let second = (generation, restored);
    assert!(commit_scope(
        &mut engine,
        &mut generation,
        b"overlay use other"
    ));
    assert!(commit_scope(
        &mut engine,
        &mut generation,
        b"overlay hide other"
    ));
    assert_eq!(current_slot(&engine), restored);
    assert!(!accepts(second, generation, &engine));
}

#[test]
fn native_sidecar_does_not_redeclare_or_change_execution() {
    let artifact = compiled_native_fixture();
    let empty_artifact = std::fs::read_to_string(
        std::env::var_os("NU_COMPLETION_NATIVE_EMPTY_FIXTURE")
            .expect("compiled empty fixture path"),
    )
    .expect("read compiled empty fixture");
    let mut engine = nu_cmd_lang::create_default_context();
    let mut ws = StateWorkingSet::new(&engine);
    let decl = read_native_module(&mut ws);
    engine.merge_delta(ws.render()).unwrap();
    let source = "publish {format: toml, name: example}";
    let mut metadata = NativeOverlay::default();
    let expected_slot = Slot {
        decl,
        param: Param::Positional(0),
    };
    let mut baseline = None;

    // Use the same real declaration in all cases. The sidecar is consumed by
    // completion only; it is never inserted into the interpreter's signature.
    for attachment in [None, Some(&artifact), Some(&empty_artifact), None] {
        let mut ws = StateWorkingSet::new(&engine);
        if let Some(artifact) = attachment {
            metadata.attach(&ws, decl, artifact).unwrap();
            let bad = artifact.replace("target.format", "target.absent");
            assert_eq!(
                metadata.attach(&ws, decl, &bad),
                Err("unknown string field")
            );
        } else {
            metadata.detach();
        }
        let offset = ws.next_span_start();
        let block = parse(&mut ws, None, source.as_bytes(), false);
        assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
        let site = wants_at(&ws, &block, offset + source.find("toml").unwrap() + 2);
        let slot = site.in_call(&ws).and_then(|call| call.slot).unwrap();
        assert_eq!(slot, expected_slot);
        assert_eq!(metadata.binding(slot).is_some(), attachment.is_some());
        if let Some(binding) = metadata.binding(slot) {
            assert_eq!(binding.field, "format");
            if attachment == Some(&empty_artifact) {
                assert!(binding.choices.is_empty());
            } else {
                assert_eq!(binding.choices, ["json", "yaml"]);
            }
        }
        let signature = ws.get_signature_shared(decl);
        assert_eq!(signature.required_positional.len(), 1);
        assert!(signature.required_positional[0].completion.is_none());
        let mut runtime = engine.clone();
        runtime.merge_delta(ws.render()).unwrap();
        let result = nu_engine::eval_block::<WithoutDebug>(
            &runtime,
            &mut Stack::new(),
            &block,
            PipelineData::empty(),
        )
        .unwrap()
        .body
        .into_value(Span::test_data())
        .unwrap();
        assert_eq!(
            result
                .as_record()
                .unwrap()
                .get("format")
                .unwrap()
                .as_str()
                .unwrap(),
            "toml"
        );
        assert_eq!(&*baseline.get_or_insert_with(|| result.clone()), &result);
    }
}

#[test]
fn removing_an_overlay_recovers_the_unchanged_legacy_signature_completion() {
    #[derive(Clone, Copy)]
    enum Overlay {
        Offer,
        OwnedEmpty,
        ExplicitFallback,
    }

    let engine = EngineState::new();
    let mut ws = StateWorkingSet::new(&engine);
    let mut sig = Signature::build("paint").required("format", SyntaxShape::String, "");
    let legacy = Completion::new_list(&["toml"]);
    sig.required_positional[0].completion = Some(legacy.clone());
    let decl = ws.add_decl(sig.predeclare());
    let source = "paint t";
    let offset = ws.next_span_start();
    let block = parse(&mut ws, None, source.as_bytes(), true);
    let readings = Readings::new(&mut ws, block, offset + source.len());
    let site = readings.site(&ws);
    let slot = site.in_call(&ws).unwrap().slot.unwrap();
    assert_eq!(
        slot,
        Slot {
            decl,
            param: Param::Positional(0)
        }
    );
    let signature = ws.get_signature_shared(slot.decl);
    let original = &signature.get_positional(0).unwrap().completion;

    // Stage fixture overlays outside the signature. Denied/remote worlds
    // never inherit providers from the original, local completion chain.
    let resolve = |overlay: Option<Overlay>, local: bool| {
        if !local {
            return None;
        }
        match overlay {
            Some(Overlay::Offer) => Some(Completion::new_list(&["text"])),
            Some(Overlay::OwnedEmpty) => None,
            None | Some(Overlay::ExplicitFallback) => original.clone(),
        }
    };
    assert_eq!(resolve(None, true), Some(legacy.clone()));
    assert_eq!(
        resolve(Some(Overlay::Offer), true),
        Some(Completion::new_list(&["text"]))
    );
    assert_eq!(resolve(Some(Overlay::OwnedEmpty), true), None);
    assert_eq!(
        resolve(Some(Overlay::ExplicitFallback), true),
        Some(legacy.clone())
    );
    assert_eq!(resolve(Some(Overlay::ExplicitFallback), false), None);
    assert_eq!(resolve(None, true), Some(legacy.clone()));
    assert_eq!(*original, Some(legacy));
}
