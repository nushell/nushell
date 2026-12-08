use nu_test_support::prelude::*;

#[test]
#[deps(NU)]
fn pickled_script_runs_without_its_sources(playground: Playground) -> Result {
    playground.file(
        "script.nu",
        "
            use lib/helper.nu
            source lib/extra.nu

            # Doubles and increments
            def main [x: int] { print (helper add-one (extra-double $x)) }
        ",
    )?;
    playground.at("lib", |lib| {
        lib.file("helper.nu", "export def add-one [x: int] { $x + 1 }")?;
        lib.file("extra.nu", "def extra-double [x: int] { $x * 2 }")?;
        Ok(())
    })?;

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'pickle script.nu' | complete")?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stderr, "");

    // The pickle holds the compiled script, module and sourced file, and it relinks against
    // a differently started engine.
    std::fs::remove_file(playground.path().join("script.nu"))?;
    std::fs::remove_dir_all(playground.path().join("lib"))?;
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu --no-std-lib -n script.nupkl 20 | complete")?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout, "41\n");

    let help: String = test()
        .cwd(playground.path())
        .run("nu -n script.nupkl --help | ansi strip")?;
    assert_contains("Doubles and increments", &help);
    assert_contains("script.nupkl <x>", help);
    Ok(())
}

#[test]
#[deps(NU)]
fn pickle_carries_what_the_shell_already_loaded(playground: Playground) -> Result {
    playground.file(
        "script.nu",
        "use lib.nu\ndef main [] { print $'(lib hi) ran' }",
    )?;
    playground.file(
        "lib.nu",
        "const GREETING = 'hi'\nexport def hi [] { $GREETING }",
    )?;
    playground.file("uses_shell.nu", "print (lib hi)")?;
    playground.file("config.nu", "use lib.nu")?;
    playground.file("env.nu", "")?;

    // This shell has parsed the script and everything it uses already.
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'source script.nu; pickle script.nu' | complete")?;
    assert_eq!(result.exit_code, 0);
    let config = "nu --config config.nu --env-config env.nu";
    for run in ["nu -n", config] {
        let result: CompleteResult = test()
            .cwd(playground.path())
            .run(format!("{run} script.nupkl | complete"))?;
        assert_eq!(result.stdout, "hi ran\n");
    }

    // `lib hi` comes from the shell, and its body reads a constant only `lib.nu` sees.
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'use lib.nu; pickle uses_shell.nu' | complete")?;
    assert_eq!(result.exit_code, 0);
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run(format!("{config} uses_shell.nupkl | complete"))?;
    assert_eq!(result.stdout, "hi\n");
    Ok(())
}

// Looking for a pickle header mustn't take bytes from a script read from a pipe.
#[cfg(unix)]
#[test]
#[deps(NU)]
fn script_from_a_pipe_runs_whole() -> Result {
    let result: CompleteResult =
        test().run("'print one; print two' | nu -n /dev/stdin | complete")?;
    assert_eq!(result.stdout, "one\ntwo\n");
    Ok(())
}

#[test]
#[deps(NU)]
fn source_or_use_of_a_pickle_says_what_it_is(playground: Playground) -> Result {
    playground.file("lib.nu", "export def hi [] { 'hi' }")?;
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'pickle lib.nu' | complete")?;
    assert_eq!(result.exit_code, 0);

    for code in ["source lib.nupkl", "use lib.nupkl"] {
        let err = test()
            .cwd(playground.path())
            .run(code)
            .expect_parse_error()?;
        assert!(
            matches!(&err, ParseError::LabeledErrorWithHelp { error, .. }
                if error == "Can't read a pickle as source code"),
            "`{code}` failed with {err:?}"
        );
    }
    Ok(())
}

#[test]
fn pickle_refuses_a_missing_script() -> Result {
    test()
        .run("pickle does-not-exist.nu")
        .expect_error_code_eq("nu::shell::io::file_not_found")
}

#[test]
#[deps(NU)]
fn pickle_writes_the_file_asked_for_but_only_over_a_pickle(playground: Playground) -> Result {
    playground.file("script.nu", "print hi")?;
    playground.file("notes.txt", "keep me")?;

    // The second time replaces the first pickle.
    for _ in 0..2 {
        let result: CompleteResult = test()
            .cwd(playground.path())
            .run("nu -n -c 'pickle script.nu -o custom.nupkl' | complete")?;
        assert_eq!(result.exit_code, 0);
    }
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n custom.nupkl | complete")?;
    assert_eq!(result.stdout, "hi\n");

    // Any other file is kept, including the script itself.
    for (output, content) in [("script.nu", "print hi"), ("notes.txt", "keep me")] {
        let err = test()
            .cwd(playground.path())
            .run_with_data("pickle script.nu -o $in", output)
            .expect_shell_error()?;
        assert_contains("isn't a pickle", err.generic_msg()?);
        assert_eq!(
            std::fs::read_to_string(playground.path().join(output))?,
            content
        );
    }
    Ok(())
}

#[test]
#[deps(NU)]
fn pickle_warns_that_it_compiles_the_shells_aliases(playground: Playground) -> Result {
    playground.file("script.nu", "print (ls)")?;

    let result: CompleteResult = test().cwd(playground.path()).run(
        "nu -n -c 'alias ls = echo aliased; pickle script.nu | get alias_warnings | to nuon' | complete",
    )?;
    assert_eq!(result.exit_code, 0);
    assert_contains("`ls` is an alias in this shell", result.stdout);
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n script.nupkl | complete")?;
    assert_eq!(result.stdout, "aliased\n");

    // Without the alias there's nothing to warn about.
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'pickle script.nu | get alias_warnings | to nuon' | complete")?;
    assert_eq!(result.stdout, "[]\n");
    Ok(())
}

#[test]
#[deps(NU)]
fn pickle_lists_parse_warnings_and_prints_them_only_on_failure(playground: Playground) -> Result {
    let example = "@example \"Greet\" { greet 1 }\ndef greet [] { 'hi' }\n";
    playground.file(
        "script.nu",
        format!("{example}def main [] {{ print (greet) }}"),
    )?;
    playground.file("broken.nu", format!("{example}def main [] {{ ls --nope }}"))?;

    let result: CompleteResult = test().cwd(playground.path()).run(
        "nu -n -c 'pickle script.nu | get parse_warnings | reject help \
            | update file { path basename } | to nuon' | complete",
    )?;
    assert_eq!(result.stderr, "");
    assert_eq!(
        result.stdout,
        "[[code, message, file, line, column, label]; [\"nu::parser::invalid_example\", \
\"Example has an error: Extra positional argument.\", \"script.nu\", 1, 26, \
\"extra positional argument\"]]\n"
    );

    // With no pickle there's no result to list them in, so they're printed with the error.
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'pickle broken.nu' | complete")?;
    assert_ne!(result.exit_code, 0);
    assert_contains("Example has an error", result.stderr.as_str());
    assert_contains("doesn't have flag `nope`", result.stderr.as_str());
    assert!(!playground.path().join("broken.nupkl").exists());
    Ok(())
}

#[test]
#[deps(NU)]
fn pickle_runs_as_a_script_whatever_overlay_is_active(playground: Playground) -> Result {
    playground.file("script.nu", "def main [] { print ran }")?;

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'module spam {}; overlay use spam; pickle script.nu' | complete")?;
    assert_eq!(result.stderr, "");
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n script.nupkl | complete")?;
    assert_eq!(result.stdout, "ran\n");
    Ok(())
}

// Like nushell's own `toolkit.nu`: a shell that loaded the script as a module has a module named
// `kit`, and the script's `use kit` has to find the directory `kit/` anyway, as `nu kit.nu` would.
#[test]
#[deps(NU)]
fn use_in_a_pickle_finds_files_not_the_shells_modules(playground: Playground) -> Result {
    playground.file("kit.nu", "export use kit *\ndef main [] { print (greet) }")?;
    playground.file("main.nu", "use kit.nu\ndef main [] { print (kit greet) }")?;
    playground.at("kit", |kit| {
        kit.file("mod.nu", "export def greet [] { 'hi from kit/' }")?;
        Ok(())
    })?;

    for setup in ["use kit.nu", "overlay use --prefix kit.nu"] {
        let result: CompleteResult = test().cwd(playground.path()).run(format!(
            "nu -n -c '{setup}; pickle kit.nu; pickle main.nu' | complete"
        ))?;
        assert_eq!(result.stderr, "", "after `{setup}`");
        for script in ["kit.nupkl", "main.nupkl"] {
            let result: CompleteResult = test()
                .cwd(playground.path())
                .run(format!("nu -n {script} | complete"))?;
            assert_eq!(result.stdout, "hi from kit/\n", "{script} after `{setup}`");
        }
    }
    Ok(())
}

#[test]
fn run_runs_a_pickle_like_its_source(playground: Playground) -> Result {
    playground.file(
        "greet.nu",
        "
                use lib/upper.nu
                # Greets by name.
                def main [name: string, --loud] {
                    let msg = $'hi ($name) ($in)'
                    if $loud { upper $msg } else { $msg }
                }
            ",
    )?;
    playground.file("double.nu", "$in | each { $in * 2 }")?;
    playground.file(
        "lib/upper.nu",
        "export def main [s: string] { $s | str uppercase }",
    )?;

    let () = test()
        .cwd(playground.path())
        .run("pickle greet.nu; pickle double.nu | ignore")?;
    std::fs::remove_file(playground.path().join("greet.nu"))?;
    std::fs::remove_file(playground.path().join("double.nu"))?;
    std::fs::remove_dir_all(playground.path().join("lib"))?;

    // `main` gets the arguments and the input, and the pickle carries the module it uses.
    test()
        .cwd(playground.path())
        .run("'x' | run greet.nupkl bob --loud")
        .expect_value_eq("HI BOB X")?;
    test()
        .cwd(playground.path())
        .run("[a b] | each { run greet.nupkl $in }")
        .expect_value_eq(["hi a a", "hi b b"])?;
    test()
        .cwd(playground.path())
        .run("module spam {}; overlay use spam; 'x' | run greet.nupkl bob")
        .expect_value_eq("hi bob x")?;

    // The arguments are bound to the pickle's `main` as to a script's: flags from a record
    // spread or written `--name=value`, its help, and an error for a flag it doesn't have.
    for args in ["bob ...{loud: true}", "bob --loud=true"] {
        test()
            .cwd(playground.path())
            .run(format!("'x' | run greet.nupkl {args}"))
            .expect_value_eq("HI BOB X")?;
    }
    test()
        .cwd(playground.path())
        .run("run greet.nupkl --help | str contains 'Greets by name.'")
        .expect_value_eq(true)?;
    test()
        .cwd(playground.path())
        .run("run greet.nupkl bob --huh")
        .expect_error_code_eq("nu::parser::unknown_flag")?;

    // Without a `main` of its own, the pickle runs on the input, whatever `main` the shell has.
    for run in ["run", "run --full-reparse"] {
        test()
            .cwd(playground.path())
            .run(format!(
                "def main [] {{ 'shell' }}; [1 2] | {run} double.nupkl"
            ))
            .expect_value_eq([2, 4])?;
    }
    Ok(())
}

// `run` compiles a script when it's parsed, but reads a pickle, or a script it runs with
// `--full-reparse`, when it runs. Removed in between, the file is reported as not found.
#[test]
fn run_of_a_file_removed_since_parsing_reports_it_missing(playground: Playground) -> Result {
    playground.file("r.nu", "'ran'")?;
    let () = test().cwd(playground.path()).run("pickle r.nu | ignore")?;
    for (file, run) in [("r.nu", "run --full-reparse"), ("r.nupkl", "run")] {
        test()
            .cwd(playground.path())
            .run(format!("mv {file} gone; {run} {file}"))
            .expect_error_code_eq("nu::shell::io::file_not_found")?;
        std::fs::rename(playground.path().join("gone"), playground.path().join(file))?;
    }
    // Compiled when parsed, the script runs without its file.
    test()
        .cwd(playground.path())
        .run("mv r.nu gone; run r.nu")
        .expect_value_eq("ran")?;
    Ok(())
}

// As from source, a pickled block lists its own commands and aliases with `scope`, and a script
// that `run` runs finds its own commands by name.
#[test]
fn pickled_blocks_find_their_own_commands(playground: Playground) -> Result {
    let code = "
        let in_run = run lib/helper.nu
        let in_closure = do { def local [] {}; scope commands | where name == local | length }
        let in_if = if true { alias al = echo; scope aliases | where name == al | length } else { 0 }
        [$in_run $in_closure $in_if]
    ";
    playground.file("script.nu", code)?;
    playground.file(
        "lib/helper.nu",
        "def inner [] {}\n[(which inner | length) (scope commands | where name == inner | length)]",
    )?;

    let () = test()
        .cwd(playground.path())
        .run("pickle script.nu | ignore")?;
    test()
        .cwd(playground.path())
        .run("run script.nupkl")
        .expect_value_eq(test_value!([[1, 1], 1, 1]))
}

// Dates in constants and literals keep their IANA time zone.
#[test]
#[deps(NU)]
fn pickled_dates_keep_their_time_zone(playground: Playground) -> Result {
    playground.file(
        "script.nu",
        "
            const zoned = 2025-03-08T12:00[America/New_York]
            def main [] { print ([$zoned 2025-11-02T01:30-05:00[America/New_York]] | to nuon) }
        ",
    )?;

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'pickle script.nu' | complete")?;
    assert_eq!(result.stderr, "");
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n script.nupkl | complete")?;
    assert_eq!(result.stderr, "");
    assert_eq!(
        result.stdout,
        "[2025-03-08T12:00:00-05:00[America/New_York], \
         2025-11-02T01:30:00-05:00[America/New_York]]\n"
    );
    Ok(())
}

#[test]
fn run_loads_a_pickle_of_any_size(playground: Playground) -> Result {
    // Hashed counters in a comment, which LZ4 can't shrink much, make the pickle larger than
    // the size limit of the scripts `run` parses.
    let noise: String = (0..150_000u64)
        .map(|i| format!("{:016x}", i.wrapping_mul(0x9E37_79B9_7F4A_7C15)))
        .collect();
    let script = format!("# {noise}\n'ran'");
    playground.file("big.nu", &script)?;

    let () = test()
        .cwd(playground.path())
        .run("pickle big.nu | ignore")?;
    let size = std::fs::metadata(playground.path().join("big.nupkl"))?.len();
    assert!(
        size > nu_protocol::parser_path::MAX_RUN_SCRIPT_BYTES,
        "the pickle has only {size} bytes"
    );
    test()
        .cwd(playground.path())
        .run("run big.nupkl")
        .expect_value_eq("ran")
}

#[test]
#[deps(NU)]
fn run_refuses_a_pickle_made_with_other_experimental_options(playground: Playground) -> Result {
    playground.file("script.nu", "'ran'")?;

    // `dc-glob` is off by default, and `run` can't switch it on for the pickle like `nu` does.
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n '--experimental-options=[dc-glob]' -c 'pickle script.nu' | complete")?;
    assert_eq!(result.exit_code, 0);
    test()
        .cwd(playground.path())
        .run("run script.nupkl")
        .expect_error_code_eq("nu::pickle::experimental_options")
}

#[test]
#[deps(NU)]
fn pickle_runs_with_the_experimental_options_it_was_made_with(playground: Playground) -> Result {
    // `dc-glob` is off by default.
    playground.file(
        "script.nu",
        "print (debug experimental-options | where identifier == dc-glob | get 0.enabled)",
    )?;

    let result: CompleteResult = test().cwd(playground.path()).run(
        "nu -n '--experimental-options=[dc-glob]' -c 'pickle script.nu -o on.nupkl' | complete",
    )?;
    assert_eq!(result.exit_code, 0);
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n on.nupkl | complete")?;
    assert_eq!(result.stdout, "true\n");

    // An option that was off when the pickle was made stays off, and asking for it says so.
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'pickle script.nu -o off.nupkl' | complete")?;
    assert_eq!(result.exit_code, 0);
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n '--experimental-options=[dc-glob]' off.nupkl | complete")?;
    assert_eq!(result.stdout, "false\n");
    assert_contains("doesn't apply to a pickle", result.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn pickled_script_is_portable(playground: Playground) -> Result {
    playground.dir("elsewhere")?;
    playground.file(
        "project/script.nu",
        "
            use lib/tools.nu
            source lib/helpers.nu
            source-env lib/vars.nu

            def main [--fail] {
                print (tools shout (greet $env.VARS_LOADED))
                print $env.TOOLS_PWD
                print $env.INNER_FILE
                print $env.HELPERS_FILE
                print $env.VARS_FILE
                if $fail { error make {msg: 'failed on purpose'} }
            }
        ",
    )?;
    playground.at("project/lib", |lib| {
        lib.file(
            "tools.nu",
            "
                export-env { export use inner.nu; $env.TOOLS_PWD = $env.FILE_PWD }
                export def shout [s: string] { $s | str uppercase }
            ",
        )?;
        lib.file(
            "inner.nu",
            "export-env { $env.INNER_FILE = $env.CURRENT_FILE }",
        )?;
        lib.file(
            "helpers.nu",
            "def greet [s: string] { $'hello ($s)' }; $env.HELPERS_FILE = $env.CURRENT_FILE",
        )?;
        lib.file(
            "vars.nu",
            "$env.VARS_LOADED = 'vars'; $env.VARS_FILE = $env.CURRENT_FILE",
        )?;
        Ok(())
    })?;

    let project = playground.path().join("project");
    let result: CompleteResult = test()
        .cwd(&project)
        .run("nu -n -c 'pickle script.nu' | complete")?;
    assert_eq!(result.exit_code, 0);

    // Only the pickle moves, and the project it came from is gone.
    let elsewhere = playground.path().join("elsewhere");
    std::fs::rename(project.join("script.nupkl"), elsewhere.join("script.nupkl"))?;
    std::fs::remove_dir_all(&project)?;

    let result: CompleteResult = test()
        .cwd(&elsewhere)
        .run("nu --no-std-lib -n script.nupkl | complete")?;
    assert_eq!(result.stderr, "");
    // The `$env.FILE_PWD` and `$env.CURRENT_FILE` of the modules and sourced files point
    // next to the pickle now.
    let lib = elsewhere.join("lib");
    assert_eq!(
        result.stdout,
        format!(
            "HELLO VARS\n{}\n{}\n{}\n{}\n",
            lib.display(),
            lib.join("inner.nu").display(),
            lib.join("helpers.nu").display(),
            lib.join("vars.nu").display()
        )
    );

    // Errors still show the source, which the pickle carries.
    let result: CompleteResult = test()
        .cwd(&elsewhere)
        .run("nu -n script.nupkl --fail | complete")?;
    assert_ne!(result.exit_code, 0);
    assert_contains("failed on purpose", &result.stderr);
    assert_contains("if $fail { error make", result.stderr);
    Ok(())
}

#[test]
#[deps(NU)]
fn pickled_script_rebases_a_source_from_the_parent_dir(playground: Playground) -> Result {
    playground.dir("moved/deeper")?;
    playground.file(
        "project/script.nu",
        "source ../shared/vars.nu; print $env.VARS_FILE",
    )?;
    playground.file("shared/vars.nu", "$env.VARS_FILE = $env.CURRENT_FILE")?;

    let project = playground.path().join("project");
    let result: CompleteResult = test()
        .cwd(&project)
        .run("nu -n -c 'pickle script.nu' | complete")?;
    assert_eq!(result.exit_code, 0);

    // The pickle moves one level deeper, so a path the parser found stays wrong.
    let deeper = playground.path().join("moved").join("deeper");
    std::fs::rename(project.join("script.nupkl"), deeper.join("script.nupkl"))?;
    std::fs::remove_dir_all(&project)?;
    std::fs::remove_dir_all(playground.path().join("shared"))?;

    let result: CompleteResult = test().cwd(&deeper).run("nu -n script.nupkl | complete")?;
    assert_eq!(result.stderr, "");
    let vars = playground
        .path()
        .join("moved")
        .join("shared")
        .join("vars.nu");
    assert_eq!(result.stdout, format!("{}\n", vars.display()));
    Ok(())
}

// Loading checks each block's IR with `IrBlock::check_bounds`, which relies on what the compiler
// emits: at most one register per instruction besides the input, and at most one file slot and
// one list or record item per instruction. The whole standard library loads, so a compiler change
// that breaks this fails here instead of refusing a user's pickle.
#[test]
#[deps(NU)]
fn the_whole_standard_library_loads_from_a_pickle(playground: Playground) -> Result {
    playground.file("std.nu", "use std *\nprint (scope commands | length) ")?;
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'pickle std.nu' | complete")?;
    assert_eq!(result.exit_code, 0, "{}", result.stderr);
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n std.nupkl | complete")?;
    assert_eq!(result.stderr, "");
    assert_eq!(result.exit_code, 0);
    Ok(())
}

#[test]
#[deps(NU)]
fn pickled_parse_time_values_come_from_where_it_runs(playground: Playground) -> Result {
    playground.dir("elsewhere")?;
    playground.file(
        "project/script.nu",
        "
            use lib/ids.nu
            use lib/ids.nu [PID]
            const pid = $nu.pid
            const neg = -$pid
            const here = path self
            const [$list_pid, $list_here] = [$nu.pid (path self)]
            const {pid: $record_pid} = {pid: $nu.pid}

            # `$nu.pid` differs between the nu that pickles and the one that runs.
            def main [--default: int = $pid] {
                let pids = [$pid $default $PID $ids.PID (-$neg) $list_pid $record_pid $ids.LIST_PID]
                print ($pids | all { $in == $nu.pid })
                print ($here | path dirname | path basename)
                print ($list_here | path dirname | path basename)
            }
        ",
    )?;
    playground.file(
        "project/lib/ids.nu",
        "export const PID = $nu.pid; export const [$LIST_PID] = [$nu.pid]",
    )?;

    // The shell's `$pid` doesn't take the place of the script's.
    let project = playground.path().join("project");
    let result: CompleteResult = test()
        .cwd(&project)
        .run("nu -n -c 'const pid = 0; pickle script.nu' | complete")?;
    assert_eq!(result.exit_code, 0);
    let elsewhere = playground.path().join("elsewhere");
    std::fs::rename(project.join("script.nupkl"), elsewhere.join("script.nupkl"))?;

    let result: CompleteResult = test()
        .cwd(&elsewhere)
        .run("nu -n script.nupkl | complete")?;
    assert_eq!(result.stderr, "");
    assert_eq!(result.stdout, "true\nelsewhere\nelsewhere\n");
    Ok(())
}

#[test]
#[deps(NU)]
fn pickled_type_aliases_relink_into_a_shell_with_its_own(playground: Playground) -> Result {
    playground.file(
        "script.nu",
        "
                use lib.nu [Name shout]
                type Count = int

                def main [n: Count, name: Name] {
                    print ($n + 1) (shout $name)
                    print (scope modules | where name == lib | get 0.type_aliases.type | to nuon)
                }
            ",
    )?;
    playground.file(
        "lib.nu",
        "export type Name = string\nexport def shout [s: Name] { $s | str uppercase }",
    )?;
    // Type aliases of the shell come before the pickle's and shift their ids.
    playground.file("config.nu", "type Elapsed = duration\ntype Size = filesize")?;
    playground.file("env.nu", "")?;

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'pickle script.nu' | complete")?;
    assert_eq!(result.exit_code, 0);

    // `scope modules` reads the module's type alias from the engine state.
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu --config config.nu --env-config env.nu script.nupkl 2 hi | complete")?;
    assert_eq!(result.stderr, "");
    assert_eq!(result.stdout, "3\nHI\n[string]\n");

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'debug pickle script.nupkl | [$in.type_aliases.name $in.modules.type_aliases] | to nuon' | complete")?;
    assert_eq!(result.stdout.trim(), "[[Name, Count], [[Name]]]");
    Ok(())
}

#[test]
#[deps(NU)]
fn depickle_writes_the_sources_back(playground: Playground) -> Result {
    playground.dir("out")?;
    let script = "use lib/tools.nu\nuse ../shared/common.nu\nprint (tools hi) (common hi)\n";
    let tools = "export def hi [] { 'tools' }";
    let common = "export def hi [] { 'common' }";
    playground.file("project/script.nu", script)?;
    playground.file("project/lib/tools.nu", tools)?;
    playground.file("shared/common.nu", common)?;

    let result: CompleteResult = test()
        .cwd(playground.path().join("project"))
        .run("nu -n -c 'pickle script.nu' | complete")?;
    assert_eq!(result.exit_code, 0);

    let out = playground.path().join("out");
    let result: CompleteResult = test()
        .cwd(&out)
        .run("nu -n -c 'depickle ../project/script.nupkl' | complete")?;
    assert_eq!(result.exit_code, 0);
    assert_eq!(std::fs::read_to_string(out.join("script.nu"))?, script);
    assert_eq!(std::fs::read_to_string(out.join("lib/tools.nu"))?, tools);
    // `..` stays inside the output directory.
    assert_eq!(
        std::fs::read_to_string(out.join("_up/shared/common.nu"))?,
        common
    );

    let result: CompleteResult = test()
        .cwd(&out)
        .run("nu -n -c 'depickle ../project/script.nupkl' | complete")?;
    assert_ne!(result.exit_code, 0);
    assert_contains("already exists", result.stderr);
    let result: CompleteResult = test()
        .cwd(&out)
        .run("nu -n -c 'depickle ../project/script.nupkl --force' | complete")?;
    assert_eq!(result.exit_code, 0);
    Ok(())
}

#[test]
#[deps(NU)]
fn debug_pickle_says_what_keeps_it_from_loading(playground: Playground) -> Result {
    playground.file("script.nu", "def main [] { print hi }")?;
    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'pickle script.nu' | complete")?;
    assert_eq!(result.exit_code, 0);

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n -c 'debug pickle script.nupkl | [$in.loads ...$in.commands.name] | to nuon' | complete")?;
    assert_eq!(result.stdout.trim(), "[true, main]");

    // A pickle from another version.
    let version = env!("CARGO_PKG_VERSION");
    let pickle = std::fs::read(playground.path().join("script.nupkl"))?;
    let at = pickle
        .windows(version.len())
        .position(|window| window == version.as_bytes())
        .expect("the header names the version");
    let mut other = pickle.clone();
    other[at] = if other[at] == b'9' { b'8' } else { b'9' };
    std::fs::write(playground.path().join("other.nupkl"), &other)?;
    let other_version = String::from_utf8_lossy(&other[at..at + version.len()]).into_owned();

    let result: CompleteResult = test().cwd(playground.path()).run(
        "nu -n -c 'debug pickle other.nupkl | [$in.loads ...$in.problems] | to nuon' | complete",
    )?;
    assert_eq!(
        result.stdout.trim(),
        format!("[false, \"expected version {version} and got {other_version}\"]")
    );

    let result: CompleteResult = test()
        .cwd(playground.path())
        .run("nu -n other.nupkl | complete")?;
    assert_ne!(result.exit_code, 0);
    assert_contains(
        format!("expected version {version} and got {other_version}"),
        result.stderr,
    );
    Ok(())
}
