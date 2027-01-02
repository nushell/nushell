//! Integration tests for caching the compiled default `display_output` hook.

use nu_cmd_base::hook::{eval_env_change_hook, eval_hook};
use nu_engine::eval_block;
use nu_parser::parse;
use nu_protocol::{
    ByteStream, ByteStreamType, DateTime, Hooks, PipelineData, PipelineMetadata, ShellError,
    Signals, Span, Value,
    ast::Block,
    debugger::WithoutDebug,
    engine::{EngineState, EnvName, Stack, StateWorkingSet},
    record,
    shell_error::generic::GenericError,
};
use nu_test_support::prelude::*;
use std::{collections::HashMap, sync::Arc};

fn new_engine() -> EngineState {
    let mut engine_state =
        nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
    // Engine rejects trailing path separators on PWD.
    let mut cwd = std::env::temp_dir();
    let _ = cwd.pop();
    if cwd.as_os_str().is_empty() {
        cwd = std::path::PathBuf::from("/");
    }
    engine_state.add_env_var("PWD".into(), Value::test_string(cwd.to_string_lossy()));
    engine_state.add_env_var("PATH".into(), Value::test_list(vec![]));
    engine_state
}

fn default_hook() -> Value {
    Value::string(Hooks::DEFAULT_DISPLAY_OUTPUT, Span::test_data())
}

fn uncached_hook() -> Value {
    Value::string(
        format!("{} ", Hooks::DEFAULT_DISPLAY_OUTPUT),
        Span::test_data(),
    )
}

/// Runs `hook` as the `display_output` hook on `input`.
fn run_display_output(
    engine: &mut EngineState,
    stack: &mut Stack,
    hook: &Value,
    input: PipelineData,
) -> std::result::Result<PipelineData, ShellError> {
    eval_hook(engine, stack, Some(input), &[], hook, "display_output")
}

/// Parse and evaluate a REPL-like line, merging its delta, deletions, and env into `engine_state`.
fn eval_repl_line(engine_state: &mut EngineState, stack: &mut Stack, code: &str) -> PipelineData {
    let output = eval_repl_line_without_merge_env(engine_state, stack, code);
    engine_state.merge_deletions(stack);
    engine_state.cleanup_stack_variables(stack);
    engine_state
        .merge_env(stack)
        .expect("merge_env should succeed");
    output
}

/// Parse and evaluate a line without calling `merge_env` yet (leaving stack config/env pending).
fn eval_repl_line_without_merge_env(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    code: &str,
) -> PipelineData {
    let (block, delta) = {
        let mut working_set = StateWorkingSet::new(engine_state);
        let block = parse(&mut working_set, Some("repl_line"), code.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "unexpected parse errors for `{code}`: {:?}",
            working_set.parse_errors
        );
        assert!(
            working_set.compile_errors.is_empty(),
            "unexpected compile errors for `{code}`: {:?}",
            working_set.compile_errors
        );
        (block, working_set.render())
    };
    engine_state
        .merge_delta(delta)
        .expect("merge_delta should succeed");
    eval_block::<WithoutDebug>(engine_state, stack, &block, PipelineData::empty())
        .expect("eval_block should succeed")
        .body
}

#[derive(Debug, PartialEq)]
enum NormalizedOutput {
    Empty,
    Bytes(ByteStreamType, Vec<u8>, Option<PipelineMetadata>),
    Text(Vec<String>, Option<PipelineMetadata>),
}

fn normalize_output(
    pipeline: PipelineData,
    engine_state: &EngineState,
) -> std::result::Result<NormalizedOutput, ShellError> {
    match pipeline {
        PipelineData::Empty => Ok(NormalizedOutput::Empty),
        PipelineData::ByteStream(stream, meta) => {
            let kind = stream.type_();
            let bytes = stream.into_bytes()?;
            Ok(NormalizedOutput::Bytes(kind, bytes, meta))
        }
        PipelineData::ListStream(stream, meta) => {
            let config = engine_state.get_config();
            let mut rendered = Vec::new();
            for item in stream {
                if let Value::Error { error, .. } = item {
                    return Err(*error);
                }
                rendered.push(item.to_expanded_string("\n", config));
            }
            Ok(NormalizedOutput::Text(rendered, meta))
        }
        PipelineData::Value(val, meta) => {
            if let Value::Error { error, .. } = val {
                return Err(*error);
            }
            let rendered = val.to_expanded_string("\n", engine_state.get_config());
            Ok(NormalizedOutput::Text(vec![rendered], meta))
        }
    }
}

fn make_ls_table() -> PipelineData {
    let date = DateTime::parse_rfc3339("2025-06-15T12:30:00Z").expect("valid rfc3339 date");
    let rows = vec![
        Value::test_record(record! {
            "name" => Value::test_string("alpha.txt"),
            "type" => Value::test_string("file"),
            "size" => Value::test_filesize(128),
            "modified" => Value::test_date(date),
        }),
        Value::test_record(record! {
            "name" => Value::test_string("subdir"),
            "type" => Value::test_string("dir"),
            "size" => Value::test_filesize(4096),
            "modified" => Value::test_date(date),
        }),
    ];
    let metadata = PipelineMetadata {
        path_columns: vec!["name".to_string()],
        ..Default::default()
    }
    .with_table_width_priority_columns(Span::test_data(), ["name"]);
    PipelineData::value(Value::test_list(rows), Some(metadata))
}

#[test]
fn cached_default_hook_matches_uncached_output_and_errors() -> Result {
    let hook = default_hook();
    let uncached = uncached_hook();

    type InputCase = (&'static str, fn() -> PipelineData);

    let cases: [InputCase; 6] = [
        ("ls_table_with_metadata", make_ls_table),
        ("record", || {
            PipelineData::value(
                Value::test_record(record! {
                    "a" => Value::test_int(1),
                    "b" => Value::test_string("hello"),
                    "nested" => Value::test_record(record! {
                        "flag" => Value::test_bool(true),
                        "items" => Value::test_list(vec![Value::test_int(10), Value::test_int(20)]),
                    }),
                }),
                None,
            )
        }),
        ("nested_list", || {
            PipelineData::value(
                Value::test_list(vec![
                    Value::test_list(vec![Value::test_int(1), Value::test_int(2)]),
                    Value::test_list(vec![
                        Value::test_int(3),
                        Value::test_list(vec![Value::test_int(4), Value::test_int(5)]),
                    ]),
                ]),
                None,
            )
        }),
        ("string", || {
            PipelineData::value(Value::test_string("plain string"), None)
        }),
        ("binary", || {
            PipelineData::value(
                Value::test_binary(vec![0x00, 0x01, 0xde, 0xad, 0xbe, 0xef]),
                None,
            )
        }),
        ("byte_stream", || {
            PipelineData::byte_stream(
                ByteStream::read_string(
                    "stream payload\n".to_string(),
                    Span::test_data(),
                    Signals::empty(),
                ),
                None,
            )
        }),
    ];

    for (label, make_input) in &cases {
        let mut engine = new_engine();
        let mut stack = Stack::new();

        // Call 1: cache miss
        let miss_out = run_display_output(&mut engine, &mut stack, &hook, make_input())?;
        assert!(
            engine.display_output_cache().is_some(),
            "{label}: call 1 should populate display_output_cache"
        );
        let miss_norm = normalize_output(miss_out, &engine)?;

        // Calls 2..=3: cache hits
        for call_idx in 2..=3 {
            let blocks_before = engine.num_blocks();
            let spans_before = engine.num_spans();
            let hit_out = run_display_output(&mut engine, &mut stack, &hook, make_input())?;
            assert_eq!(
                engine.num_blocks(),
                blocks_before,
                "{label}: call {call_idx} should not add blocks"
            );
            assert_eq!(
                engine.num_spans(),
                spans_before,
                "{label}: call {call_idx} should not add spans"
            );
            let hit_norm = normalize_output(hit_out, &engine)?;
            assert_eq!(
                hit_norm, miss_norm,
                "{label}: call {call_idx} hit output must match miss output"
            );
        }

        // Uncached control (trailing space bypasses cache gate)
        let mut uncached_engine = new_engine();
        let mut uncached_stack = Stack::new();
        let uncached_out = run_display_output(
            &mut uncached_engine,
            &mut uncached_stack,
            &uncached,
            make_input(),
        )?;
        assert!(
            uncached_engine.display_output_cache().is_none(),
            "{label}: uncached hook must not populate cache"
        );
        let uncached_norm = normalize_output(uncached_out, &uncached_engine)?;
        assert_eq!(
            miss_norm, uncached_norm,
            "{label}: cached hook output must match uncached hook output"
        );
    }

    // Value::Error: identical ShellError & spans between miss, hit, and uncached
    let make_err_input = || {
        PipelineData::value(
            Value::error(
                ShellError::Generic(GenericError::new("boom", "bad value", Span::new(3, 9))),
                Span::new(3, 9),
            ),
            None,
        )
    };
    {
        let mut engine = new_engine();
        let mut stack = Stack::new();
        let miss_err = run_display_output(&mut engine, &mut stack, &hook, make_err_input())
            .expect_err("Value::Error must propagate on cache miss");
        assert!(engine.display_output_cache().is_some());

        let blocks_before = engine.num_blocks();
        let spans_before = engine.num_spans();
        let hit_err = run_display_output(&mut engine, &mut stack, &hook, make_err_input())
            .expect_err("Value::Error must propagate on cache hit");
        assert_eq!(engine.num_blocks(), blocks_before);
        assert_eq!(engine.num_spans(), spans_before);

        let mut uncached_engine = new_engine();
        let mut uncached_stack = Stack::new();
        let uncached_err = run_display_output(
            &mut uncached_engine,
            &mut uncached_stack,
            &uncached,
            make_err_input(),
        )
        .expect_err("Value::Error must propagate on uncached hook");

        assert_eq!(format!("{miss_err:?}"), format!("{hit_err:?}"));
        assert_eq!(format!("{miss_err:?}"), format!("{uncached_err:?}"));
    }

    // Date with pending stack `$env.config.datetime_format.normal` change:
    // verifies `eval_hook` still runs `engine_state.merge_env(stack)` on both miss and hit
    // before `PipelineData::print_raw` reads `engine_state.get_config()`.
    let date_val = Value::test_date(
        DateTime::parse_rfc3339("2025-06-15T12:30:00Z").expect("valid rfc3339 date"),
    );

    // Miss with pending config update
    let mut miss_engine = new_engine();
    let mut miss_stack = Stack::new();
    eval_repl_line_without_merge_env(
        &mut miss_engine,
        &mut miss_stack,
        r#"$env.config.datetime_format.normal = "%Y""#,
    );
    assert_eq!(miss_engine.get_config().datetime_format.normal, None);
    let miss_date_out = run_display_output(
        &mut miss_engine,
        &mut miss_stack,
        &hook,
        PipelineData::value(date_val.clone(), None),
    )?;
    assert_eq!(
        miss_engine.get_config().datetime_format.normal.as_deref(),
        Some("%Y")
    );
    let miss_date_norm = normalize_output(miss_date_out, &miss_engine)?;
    assert_eq!(
        miss_date_norm,
        NormalizedOutput::Text(vec!["2025".to_string()], None)
    );

    // Hit with pending config update
    let mut hit_engine = new_engine();
    let mut hit_stack = Stack::new();
    let _ = run_display_output(
        &mut hit_engine,
        &mut hit_stack,
        &hook,
        PipelineData::value(Value::test_int(1), None),
    )?;
    assert!(hit_engine.display_output_cache().is_some());
    eval_repl_line_without_merge_env(
        &mut hit_engine,
        &mut hit_stack,
        r#"$env.config.datetime_format.normal = "%Y""#,
    );
    assert_eq!(hit_engine.get_config().datetime_format.normal, None);
    let blocks_before = hit_engine.num_blocks();
    let spans_before = hit_engine.num_spans();
    let hit_date_out = run_display_output(
        &mut hit_engine,
        &mut hit_stack,
        &hook,
        PipelineData::value(date_val.clone(), None),
    )?;
    assert_eq!(hit_engine.num_blocks(), blocks_before);
    assert_eq!(hit_engine.num_spans(), spans_before);
    assert_eq!(
        hit_engine.get_config().datetime_format.normal.as_deref(),
        Some("%Y")
    );
    let hit_date_norm = normalize_output(hit_date_out, &hit_engine)?;
    assert_eq!(hit_date_norm, miss_date_norm);

    // Uncached with pending config update
    let mut uncached_engine = new_engine();
    let mut uncached_stack = Stack::new();
    eval_repl_line_without_merge_env(
        &mut uncached_engine,
        &mut uncached_stack,
        r#"$env.config.datetime_format.normal = "%Y""#,
    );
    let uncached_date_out = run_display_output(
        &mut uncached_engine,
        &mut uncached_stack,
        &uncached,
        PipelineData::value(date_val, None),
    )?;
    assert_eq!(
        uncached_engine
            .get_config()
            .datetime_format
            .normal
            .as_deref(),
        Some("%Y")
    );
    let uncached_date_norm = normalize_output(uncached_date_out, &uncached_engine)?;
    assert_eq!(uncached_date_norm, miss_date_norm);

    Ok(())
}

#[test]
fn warmed_hook_adds_no_blocks_or_spans_across_ordinary_repl_lines() -> Result {
    let mut engine = new_engine();
    let mut stack = Stack::new();
    let hook = default_hook();

    // Call 1 (miss): parses and caches the default display_output hook.
    let blocks_before = engine.num_blocks();
    let spans_before = engine.num_spans();
    let _ = run_display_output(
        &mut engine,
        &mut stack,
        &hook,
        PipelineData::value(Value::test_int(1), None),
    )?;
    assert!(engine.num_blocks() > blocks_before);
    assert!(engine.num_spans() > spans_before);
    let cached_ptr = Arc::as_ptr(
        engine
            .display_output_cache()
            .expect("call 1 should populate display_output_cache"),
    );

    let assert_zero_growth_hit = |engine: &mut EngineState, stack: &mut Stack, label: &str| {
        let blocks_before = engine.num_blocks();
        let spans_before = engine.num_spans();
        let out = run_display_output(
            engine,
            stack,
            &hook,
            PipelineData::value(Value::test_int(42), None),
        )
        .unwrap_or_else(|err| panic!("{label}: run_display_output failed: {err}"));
        let val = out.into_value(Span::test_data()).expect("output value");
        assert_eq!(val, Value::test_int(42), "{label}: unexpected hook output");
        assert_eq!(
            engine.num_blocks(),
            blocks_before,
            "{label}: cache hit must add 0 blocks"
        );
        assert_eq!(
            engine.num_spans(),
            spans_before,
            "{label}: cache hit must add 0 spans"
        );
        let current_ptr = Arc::as_ptr(
            engine
                .display_output_cache()
                .unwrap_or_else(|| panic!("{label}: cache must remain populated")),
        );
        assert_eq!(
            current_ptr, cached_ptr,
            "{label}: cache entry should not be recompiled"
        );
    };

    // Call 2: immediate cache hit
    assert_zero_growth_hit(&mut engine, &mut stack, "call 2");

    // Ordinary expression
    let _ = eval_repl_line(&mut engine, &mut stack, "1 + 1");
    assert_zero_growth_hit(&mut engine, &mut stack, "after `1 + 1`");

    // Variable binding
    let _ = eval_repl_line(&mut engine, &mut stack, "let x = 1");
    assert_zero_growth_hit(&mut engine, &mut stack, "after `let x = 1`");

    // Variable shadow + stack variable cleanup
    let _ = eval_repl_line(&mut engine, &mut stack, "let x = 2");
    assert_zero_growth_hit(&mut engine, &mut stack, "after shadowing `let x = 2`");

    // Variable removal (`unlet` + `merge_deletions`)
    let _ = eval_repl_line(&mut engine, &mut stack, "unlet $x");
    assert_zero_growth_hit(&mut engine, &mut stack, "after `unlet $x`");

    // Environment mutation + `env_change` string hook binding `$before` / `$after`
    let _ = eval_repl_line(&mut engine, &mut stack, "$env.FOO = 1");
    let mut env_change_hooks: HashMap<EnvName, Vec<Value>> = HashMap::new();
    env_change_hooks.insert(
        EnvName::from("FOO"),
        vec![Value::string(
            r#"$env.ENV_CHANGE_SEEN = $"($before)->($after)""#,
            Span::test_data(),
        )],
    );
    eval_env_change_hook(&env_change_hooks, &mut engine, &mut stack)?;
    assert_eq!(
        stack
            .get_env_var(&engine, "ENV_CHANGE_SEEN")
            .and_then(|v| v.as_str().ok()),
        Some("->1")
    );
    assert_zero_growth_hit(
        &mut engine,
        &mut stack,
        "after `$env.FOO = 1` and env_change string hook",
    );

    Ok(())
}

#[test]
fn overrides_and_hides_invalidate_cache_and_preserve_semantics(playground: Playground) -> Result {
    let hook = default_hook();
    let uncached = uncached_hook();
    let one = || PipelineData::value(Value::test_int(1), None);

    let warm_engine = || -> std::result::Result<(EngineState, Stack), ShellError> {
        let mut engine = new_engine();
        let mut stack = Stack::new();
        let _ = run_display_output(&mut engine, &mut stack, &hook, one())?;
        assert!(engine.display_output_cache().is_some());
        Ok((engine, stack))
    };

    let assert_cached_hit = |engine: &mut EngineState,
                             stack: &mut Stack,
                             input: PipelineData,
                             expected_ptr: *const Block,
                             label: &str|
     -> std::result::Result<PipelineData, ShellError> {
        let blocks_before = engine.num_blocks();
        let spans_before = engine.num_spans();
        let out = run_display_output(engine, stack, &hook, input)?;
        assert_eq!(engine.num_blocks(), blocks_before, "{label}: 0 blocks");
        assert_eq!(engine.num_spans(), spans_before, "{label}: 0 spans");
        assert_eq!(
            engine.display_output_cache().map(Arc::as_ptr),
            Some(expected_ptr),
            "{label}: cache entry reused"
        );
        Ok(out)
    };

    let run_miss_then_hit = |engine: &mut EngineState,
                             stack: &mut Stack,
                             make_input: &dyn Fn() -> PipelineData,
                             label: &str|
     -> std::result::Result<(PipelineData, PipelineData), ShellError> {
        let out1 = run_display_output(engine, stack, &hook, make_input())?;
        let ptr = Arc::as_ptr(
            engine
                .display_output_cache()
                .unwrap_or_else(|| panic!("{label}: call 1 should populate cache")),
        );
        let out2 = assert_cached_hit(engine, stack, make_input(), ptr, label)?;
        Ok((out1, out2))
    };

    // 1a. Multi-word `table -e` override with stock `term size`: invalidates on define,
    //     caches with zero growth, matches uncached output, and invalidates again on `hide`.
    {
        let (mut engine, mut stack) = warm_engine()?;
        let _ = eval_repl_line(
            &mut engine,
            &mut stack,
            r#"def "table -e" [] { "wide override" }"#,
        );
        assert!(engine.display_output_cache().is_none());

        let (miss_out, hit_out) = run_miss_then_hit(&mut engine, &mut stack, &one, "1a override")?;
        let miss_norm = normalize_output(miss_out, &engine)?;
        let hit_norm = normalize_output(hit_out, &engine)?;
        let uncached_out = run_display_output(&mut engine, &mut stack, &uncached, one())?;
        let uncached_norm = normalize_output(uncached_out, &engine)?;
        assert_eq!(miss_norm, uncached_norm);
        assert_eq!(hit_norm, uncached_norm);

        let _ = eval_repl_line(&mut engine, &mut stack, r#"hide "table -e""#);
        assert!(engine.display_output_cache().is_none());

        let (rec1, rec2) = run_miss_then_hit(&mut engine, &mut stack, &one, "1a hide recovery")?;
        assert_eq!(rec1.into_value(Span::test_data())?, Value::test_int(1));
        assert_eq!(rec2.into_value(Span::test_data())?, Value::test_int(1));
    }

    // 1b. Both `term size` (>= 100 cols) and `table -e` overrides: invalidates, returns wide
    //     override, and caches with zero block/span growth.
    {
        let (mut engine, mut stack) = warm_engine()?;
        let _ = eval_repl_line(
            &mut engine,
            &mut stack,
            r#"
                def "term size" [] { {columns: 200, rows: 50} }
                def "table -e" [] { "wide override" }
            "#,
        );
        assert!(engine.display_output_cache().is_none());

        let (out1, out2) = run_miss_then_hit(&mut engine, &mut stack, &one, "1b override")?;
        assert_eq!(
            out1.into_value(Span::test_data())?,
            Value::test_string("wide override")
        );
        assert_eq!(
            out2.into_value(Span::test_data())?,
            Value::test_string("wide override")
        );
    }

    // 2. `def table [--expand (-e)] { "custom table" }`: invalidates and caches with zero growth.
    {
        let (mut engine, mut stack) = warm_engine()?;
        let _ = eval_repl_line(
            &mut engine,
            &mut stack,
            r#"def table [--expand (-e)] { "custom table" }"#,
        );
        assert!(engine.display_output_cache().is_none());

        let (out1, out2) = run_miss_then_hit(&mut engine, &mut stack, &one, "case 2 def table")?;
        assert_eq!(
            out1.into_value(Span::test_data())?,
            Value::test_string("custom table")
        );
        assert_eq!(
            out2.into_value(Span::test_data())?,
            Value::test_string("custom table")
        );
    }

    // 3. `alias table = table -w 40`: invalidates, caches with zero growth, and matches uncached.
    {
        let (mut engine, mut stack) = warm_engine()?;
        let _ = eval_repl_line(&mut engine, &mut stack, "alias table = table -w 40");
        assert!(engine.display_output_cache().is_none());

        let (miss_out, hit_out) =
            run_miss_then_hit(&mut engine, &mut stack, &make_ls_table, "case 3 alias")?;
        let miss_norm = normalize_output(miss_out, &engine)?;
        let hit_norm = normalize_output(hit_out, &engine)?;
        let uncached_out = run_display_output(&mut engine, &mut stack, &uncached, make_ls_table())?;
        let uncached_norm = normalize_output(uncached_out, &engine)?;
        assert_eq!(miss_norm, uncached_norm);
        assert_eq!(hit_norm, uncached_norm);
    }

    // 4. `def "term size" [] { {columns: 200, rows: 50} }`: invalidates, evaluates the wide
    //    `table -e` branch, and caches with zero block/span growth.
    {
        let nested_table = Value::test_list(vec![Value::test_record(record! {
            "a" => Value::test_int(1),
            "b" => Value::test_record(record! {
                "x" => Value::test_int(10),
                "y" => Value::test_int(20),
            }),
        })]);
        let make_nested = || PipelineData::value(nested_table.clone(), None);

        let (mut engine, mut stack) = warm_engine()?;
        let _ = eval_repl_line(
            &mut engine,
            &mut stack,
            r#"def "term size" [] { {columns: 200, rows: 50} }"#,
        );
        assert!(engine.display_output_cache().is_none());

        let (hook_out, hit_out) =
            run_miss_then_hit(&mut engine, &mut stack, &make_nested, "case 4 term size")?;
        let hook_norm = normalize_output(hook_out, &engine)?;
        let hit_norm = normalize_output(hit_out, &engine)?;

        let mut ref_engine = new_engine();
        let mut ref_stack = Stack::new();
        let explicit_hook = Value::string("table -e", Span::test_data());
        let explicit_out = run_display_output(
            &mut ref_engine,
            &mut ref_stack,
            &explicit_hook,
            make_nested(),
        )?;
        let explicit_norm = normalize_output(explicit_out, &ref_engine)?;
        assert_eq!(hook_norm, explicit_norm);
        assert_eq!(hit_norm, explicit_norm);
    }

    // 5. Overlay shadowing `table` invalidates, caches overlay version, and recovers on `overlay hide`.
    {
        let (mut engine, mut stack) = warm_engine()?;
        let _ = eval_repl_line(
            &mut engine,
            &mut stack,
            r#"overlay new tmp; def table [--expand (-e)] { "overlay table" }"#,
        );
        assert!(engine.display_output_cache().is_none());

        let (out1, out2) = run_miss_then_hit(&mut engine, &mut stack, &one, "case 5 overlay")?;
        assert_eq!(
            out1.into_value(Span::test_data())?,
            Value::test_string("overlay table")
        );
        assert_eq!(
            out2.into_value(Span::test_data())?,
            Value::test_string("overlay table")
        );

        let _ = eval_repl_line(&mut engine, &mut stack, "overlay hide tmp");
        assert!(engine.display_output_cache().is_none());

        let (rec1, rec2) = run_miss_then_hit(&mut engine, &mut stack, &one, "case 5 hide")?;
        assert_eq!(rec1.into_value(Span::test_data())?, Value::test_int(1));
        assert_eq!(rec2.into_value(Span::test_data())?, Value::test_int(1));
    }

    // 6. Overlay keyword aliases (`overlay use` and `overlay hide`) never cache:
    //    `overlay use` stays uncached across repeated calls before and after editing `m.nu`.
    {
        playground.file("m.nu", "export-env { $env.RELOADED = 'v1' }\n")?;
        let module_path = playground.path().join("m.nu");
        let setup_aliases = format!(
            "alias table = overlay use `{}`\nalias \"table -e\" = overlay use `{}`",
            module_path.display(),
            module_path.display(),
        );

        let mut engine = new_engine();
        let mut stack = Stack::new();
        let _ = eval_repl_line(&mut engine, &mut stack, &setup_aliases);

        for call_idx in 1..=2 {
            let _ = run_display_output(&mut engine, &mut stack, &hook, one())?;
            assert!(
                engine.display_output_cache().is_none(),
                "overlay use alias call {call_idx} must remain uncached"
            );
            assert_eq!(
                stack
                    .get_env_var(&engine, "RELOADED")
                    .and_then(|v| v.as_str().ok()),
                Some("v1")
            );
        }

        std::fs::write(&module_path, "export-env { $env.RELOADED = 'v2' }\n")?;

        let _ = run_display_output(&mut engine, &mut stack, &hook, one())?;
        assert!(engine.display_output_cache().is_none());
        assert_eq!(
            stack
                .get_env_var(&engine, "RELOADED")
                .and_then(|v| v.as_str().ok()),
            Some("v2")
        );

        // `overlay hide` alias also stays uncached.
        let (mut engine, mut stack) = warm_engine()?;
        let _ = eval_repl_line(
            &mut engine,
            &mut stack,
            r#"overlay new tmp; alias table = overlay hide tmp; alias "table -e" = overlay hide tmp"#,
        );
        assert!(engine.display_output_cache().is_none());
        let _ = run_display_output(&mut engine, &mut stack, &hook, one())?;
        assert!(
            engine.display_output_cache().is_none(),
            "overlay hide alias must remain uncached"
        );
    }

    // 7. `overlay new no_table; hide table` invalidates the cache, fails (matching uncached
    //    behavior), and recovers after `overlay hide no_table`.
    {
        let (mut engine, mut stack) = warm_engine()?;
        let _ = eval_repl_line(&mut engine, &mut stack, "overlay new no_table; hide table");
        assert!(engine.display_output_cache().is_none());

        let hidden_err = run_display_output(&mut engine, &mut stack, &hook, one())
            .expect_err("hidden `table` must fail instead of reusing the cached block");

        // Compare against uncached control to confirm identical failure semantics.
        let uncached_err = run_display_output(&mut engine, &mut stack, &uncached, one())
            .expect_err("hidden `table` must also fail on uncached hook");
        assert_eq!(hidden_err.to_string(), uncached_err.to_string());

        let _ = eval_repl_line(&mut engine, &mut stack, "overlay hide no_table");
        assert!(engine.display_output_cache().is_none());
        let _ = run_display_output(&mut engine, &mut stack, &hook, one())?;
        assert!(
            engine.display_output_cache().is_some(),
            "cache must recover after `overlay hide no_table`"
        );

        // Also verify a parse-failing override (`def table []` rejects `-e`) returns a parse
        // error, stays uncached, and recovers after `overlay hide`.
        let _ = eval_repl_line(
            &mut engine,
            &mut stack,
            r#"overlay new bad_table; def table [] { "bad" }"#,
        );
        assert!(engine.display_output_cache().is_none());
        let parse_err = run_display_output(&mut engine, &mut stack, &hook, one())
            .expect_err("incompatible `table` override must produce a hook parse error");
        assert!(
            parse_err
                .to_string()
                .contains("Failed to run display_output hook"),
            "unexpected parse error: {parse_err}"
        );
        assert!(engine.display_output_cache().is_none());

        let _ = eval_repl_line(&mut engine, &mut stack, "overlay hide bad_table");
        let _ = run_display_output(&mut engine, &mut stack, &hook, one())?;
        assert!(
            engine.display_output_cache().is_some(),
            "cache must recover after `overlay hide bad_table`"
        );
    }

    // 8. Custom `def table` capturing an outer `let` across shadowing + `$in`-using alias:
    //    both cache cleanly with zero block/span growth and match uncached semantics.
    {
        let (mut engine, mut stack) = warm_engine()?;
        let _ = eval_repl_line(
            &mut engine,
            &mut stack,
            r#"let tag = "v1"; def table [--expand (-e)] { $tag }"#,
        );
        assert!(engine.display_output_cache().is_none());

        let (out1, out2) = run_miss_then_hit(&mut engine, &mut stack, &one, "8a capture")?;
        let cached_ptr = Arc::as_ptr(engine.display_output_cache().expect("8a cached"));
        assert_eq!(
            out1.into_value(Span::test_data())?,
            Value::test_string("v1")
        );
        assert_eq!(
            out2.into_value(Span::test_data())?,
            Value::test_string("v1")
        );

        let _ = eval_repl_line(&mut engine, &mut stack, r#"let tag = "v2""#);
        let out3 = assert_cached_hit(&mut engine, &mut stack, one(), cached_ptr, "8a shadow")?;
        assert_eq!(
            out3.into_value(Span::test_data())?,
            Value::test_string("v1")
        );

        let uncached_out = run_display_output(&mut engine, &mut stack, &uncached, one())?;
        assert_eq!(
            uncached_out.into_value(Span::test_data())?,
            Value::test_string("v1")
        );

        // `$in`-using alias caches cleanly with zero block/span growth.
        let (mut engine, mut stack) = warm_engine()?;
        let _ = eval_repl_line(
            &mut engine,
            &mut stack,
            r#"alias table = echo $in; alias "table -e" = echo $in"#,
        );
        assert!(engine.display_output_cache().is_none());

        let input42 = || PipelineData::value(Value::test_int(42), None);
        let (out1, out2) = run_miss_then_hit(&mut engine, &mut stack, &input42, "8b $in alias")?;
        assert_eq!(out1.into_value(Span::test_data())?, Value::test_int(42));
        assert_eq!(out2.into_value(Span::test_data())?, Value::test_int(42));
    }

    Ok(())
}

#[test]
fn cache_respects_hook_role_and_hook_shapes() -> Result {
    let hook = default_hook();

    // 1. Record hook `{ code: DEFAULT_DISPLAY_OUTPUT }` caches under "display_output"
    {
        let mut engine = new_engine();
        let mut stack = Stack::new();
        let record_hook = Value::test_record(record! {
            "code" => hook.clone(),
        });
        let _ = run_display_output(
            &mut engine,
            &mut stack,
            &record_hook,
            PipelineData::value(Value::test_int(7), None),
        )?;
        assert!(engine.display_output_cache().is_some());

        let blocks_before = engine.num_blocks();
        let spans_before = engine.num_spans();
        let out = run_display_output(
            &mut engine,
            &mut stack,
            &record_hook,
            PipelineData::value(Value::test_int(7), None),
        )?;
        assert_eq!(out.into_value(Span::test_data())?, Value::test_int(7));
        assert_eq!(engine.num_blocks(), blocks_before);
        assert_eq!(engine.num_spans(), spans_before);
    }

    // 2. List hook `[DEFAULT_DISPLAY_OUTPUT]` does NOT cache
    {
        let mut engine = new_engine();
        let mut stack = Stack::new();
        let list_hook = Value::test_list(vec![hook.clone()]);
        let _ = run_display_output(
            &mut engine,
            &mut stack,
            &list_hook,
            PipelineData::value(Value::test_int(7), None),
        )?;
        assert!(engine.display_output_cache().is_none());
    }

    // 3. Running DEFAULT_DISPLAY_OUTPUT and failing hooks under "pre_prompt" never populates
    //    `display_output_cache` and preserves role-specific synthetic file names.
    {
        let mut engine = new_engine();
        let mut stack = Stack::new();

        let _ = eval_hook(&mut engine, &mut stack, None, &[], &hook, "pre_prompt")?;
        assert!(engine.display_output_cache().is_none());
        assert!(
            engine.files().any(|f| &*f.name == "pre_prompt hook"),
            "expected synthetic `pre_prompt hook` file entry"
        );
        assert!(
            !engine.files().any(|f| &*f.name == "display_output hook"),
            "pre_prompt hook must not register `display_output hook` file entry"
        );

        let broken_hook = Value::string("if (", Span::test_data());
        let parse_err = eval_hook(
            &mut engine,
            &mut stack,
            None,
            &[],
            &broken_hook,
            "pre_prompt",
        )
        .expect_err("broken pre_prompt hook must fail");
        assert!(engine.display_output_cache().is_none());
        assert!(
            parse_err
                .to_string()
                .contains("Failed to run pre_prompt hook"),
            "unexpected parse error message: {parse_err}"
        );

        let runtime_err_hook = Value::string("1 / 0", Span::test_data());
        let runtime_err = eval_hook(
            &mut engine,
            &mut stack,
            None,
            &[],
            &runtime_err_hook,
            "pre_prompt",
        )
        .expect_err("runtime-failing pre_prompt hook must fail");
        assert!(engine.display_output_cache().is_none());
        let err_span = match runtime_err {
            ShellError::DivisionByZero { span } => span,
            other => panic!("expected DivisionByZero, got {other:?}"),
        };
        let err_file = engine
            .files()
            .find(|f| f.covered_span.contains_span(err_span))
            .expect("error span should map to synthetic hook file");
        assert_eq!(&*err_file.name, "pre_prompt hook");
    }

    Ok(())
}

#[test]
fn env_alias_keeps_shadowed_variable_in_repl() -> Result {
    let mut engine = new_engine();
    let mut stack = Stack::new();
    let _ = eval_repl_line(&mut engine, &mut stack, "let x = 'a'");
    let _ = eval_repl_line(&mut engine, &mut stack, "alias f = FOO=$x echo $env.FOO");
    let _ = eval_repl_line(&mut engine, &mut stack, "let x = 'b'");
    let output = eval_repl_line(&mut engine, &mut stack, "f");
    assert_eq!(
        output.into_value(Span::test_data())?,
        Value::test_string("a")
    );
    Ok(())
}

#[rstest::rstest]
#[case::single_read("{|| $in | table }")]
#[case::read_in_condition("{|| if ($in | is-empty) { '' } else { $in | table } }")]
#[case::read_after_inspect("{|| let _ = ($in | length); $in | table }")]
fn closure_display_output_preserves_ls_colors(#[case] hook_src: &str) -> Result {
    let mut engine = new_engine();
    let mut stack = Stack::new();
    let _ = eval_repl_line(
        &mut engine,
        &mut stack,
        "$env.config.use_ansi_coloring = true",
    );
    let _ = eval_repl_line(
        &mut engine,
        &mut stack,
        "$env.config.shell_integration.osc8 = false",
    );

    let direct_hook = Value::string("table", Span::test_data());
    let expected = normalize_output(
        run_display_output(&mut engine, &mut stack, &direct_hook, make_ls_table())?,
        &engine,
    )?;
    let closure = eval_repl_line(&mut engine, &mut stack, hook_src).into_value(Span::test_data())?;
    let actual = normalize_output(
        run_display_output(&mut engine, &mut stack, &closure, make_ls_table())?,
        &engine,
    )?;
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
fn closure_display_output_ignoring_in_does_not_leak_ls_colors() -> Result {
    let mut engine = new_engine();
    let mut stack = Stack::new();
    let _ = eval_repl_line(
        &mut engine,
        &mut stack,
        "$env.config.use_ansi_coloring = true",
    );
    let _ = eval_repl_line(
        &mut engine,
        &mut stack,
        "$env.config.shell_integration.osc8 = false",
    );

    let direct_hook = Value::string("table", Span::test_data());
    let expected = normalize_output(
        run_display_output(&mut engine, &mut stack, &direct_hook, make_ls_table())?,
        &engine,
    )?;

    // Confirm rendering without path_columns actually differs, so the equality checks verify
    // LS_COLORS styling rather than plain table output.
    let plain_input = match make_ls_table() {
        PipelineData::Value(val, _) => PipelineData::value(val, None),
        other => other,
    };
    let plain = normalize_output(
        run_display_output(&mut engine, &mut stack, &direct_hook, plain_input)?,
        &engine,
    )?;
    assert_ne!(
        expected, plain,
        "ls table with path_columns must differ from unstyled table"
    );

    // A closure that ignores `$in` must not inherit `ls` path metadata on its own output.
    let ignore_hook = eval_repl_line(
        &mut engine,
        &mut stack,
        "{|| [[name type]; [alpha.txt file] [subdir dir]] | table }",
    )
    .into_value(Span::test_data())?;
    let with_ls_input = normalize_output(
        run_display_output(&mut engine, &mut stack, &ignore_hook, make_ls_table())?,
        &engine,
    )?;
    let with_empty_input = normalize_output(
        run_display_output(&mut engine, &mut stack, &ignore_hook, PipelineData::empty())?,
        &engine,
    )?;
    assert_eq!(
        with_ls_input, with_empty_input,
        "closure ignoring `$in` must not leak ls metadata"
    );

    Ok(())
}
