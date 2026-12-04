# Audit of the completion tests

Which of the old tests the new harnesses make unnecessary, and which stay.

Applied: the seven `command_*_with_filecompletion` / `_with_globcompletion` tests became one
`command_with_filecompletion` rstest over the command names (each command now carries its own path
annotation, so the cases are kept, not dropped). The cases that used the removed `substring`
algorithm are read as `fuzzy`, which is what `substring` now means. Kept against the audit:
`stale_file_completions_do_not_answer_a_flag_token` is a two-sided cache test the narrowing
property does not imply (it asserts the warm cache lists files *and* that `--ra` does not).

Verdicts:

* **keep**: checks a behavior no property covers (a specific escaping style, a specific site, an API contract).
* **subsumed-by-`<property>`**: a property in `properties.rs` certainly covers it.
* **redundant-with-`<test>`**: the same assertions as another old test; fold them together.
* **obsolete**: tests a behavior the redesign removes (the `substring` algorithm; no test here touches the menu layouts or the `quick`/`partial`/`persistent_menus` flags). The behavior under test mostly survives, so these are *port*, not *delete*.

The properties are deliberately narrow (no panic, sane spans, the escaping round trip for file names, narrowing and cache coherence, ranking laws), so most tests are `keep`.

## Counts

As built: 128 test functions in `mod.rs` (98 `#[test]` + 30 `#[rstest]`), 128 `#[case]` rows in
`mod.rs`, and 12 test functions in `regressions.rs`. Two ignored tests from the old suite were
deleted: `type_inferenced_operator_completions` asserted counts the new operator tables no longer
produce, and `clip_subcommands_show_before_and_after_use` needs the experimental `native-clip`
feature. Typed operator completion is covered by `taking.rs` and `pipelines.rs`; the subcommand
site by `taking.rs` and `regressions.rs`.

| verdict | test functions |
|---|---|
| keep | 128 |
| subsumed | 0 |
| redundant | 0 (folded: the seven `command_*` cases and `list_completions_extern`) |
| obsolete | 0 (ported: the three `substring` cases) |
| deleted | 2 |

The new suites outside `mod.rs`/`regressions.rs` are:

* `properties.rs` — no panic, sane spans, file-name escaping, narrowing and cache coherence, ranking laws.
* `pipelines.rs`, `closure_values.rs`, `taking.rs` — the type that flows and what it offers (`$in`, closures, columns, values, operators).
* `delegation.rs` — `sudo`/`env`/`timeout`-style wrappers and returned `{delegate: …}`.
* `usage.rs`, `ranking_corpus.rs` — history ranking and the fuzzy corpus.
* `git_scripts.rs`, `ssh_scripts.rs`, `nu_scripts.rs` — the external completion corpora; they are `#[ignore]`d because they need a `NU_SCRIPTS_DIR` checkout, so they no longer report a pass without testing anything.
* `hints/mod.rs` — the history hinter.
* `nu-std/tests/test_completions.nu` — `ssh-hosts` and `delegate`.
* `tests/repl/test_debug_complete.rs`, `test_commandline.rs` — the REPL-facing commands.

Not audited: the fixtures, helpers (`run_external_completion*`, `custom_completer_with_options`, `match_dir_content_for_dotnu`) and `support/`.


## Custom parameter completers (`def f [x: string@comp]`) and their options

| test | verdict | rationale |
|---|---|---|
| `misc_command_argument_completions` | keep | 13 cases: flags in nested blocks and after the cursor, plus the dynamic (plugin) completion API. Nested-block and after-cursor sites are unique; the property only checks span sanity there. |
| `misc_custom_completions` | keep | 4 cases: command name, argument, argument after the cursor and piped. Unique site coverage. |
| `customcompletions_override_options` | keep | Overrides the configured `fuzzy` with `prefix`, which changes the order it asserts. |
| `customcompletions_inherit_options` | keep | Config `fuzzy` + `case_sensitive` inherited by a completer's options; exact fuzzy order asserted. |
| `customcompletions_no_sort` | keep | `sort: false` keeps the completer's order and `match_indices`; unique. |
| `customcompletions_no_filter` | keep | `filter: false` returns non-matching items; unique. |
| `custom_completions_override_span` | keep | 10 cases of the returned `span` record (clamping, negative, wrong types). The property never feeds the engine a malformed span. |
| `a_malformed_part_costs_only_that_part` | keep | 5 cases of tolerated malformed completion records; unique error tolerance. |
| `a_malformed_options_keeps_the_completions_beside_it` | keep | 3 cases of malformed `options`; unique. |
| `custom_completions_override_display_value` | keep | Matches against `display_override`; ported to `fuzzy`, which is what `substring` means now. |
| `custom_completions_filter_by_description` | keep | `match_description` option; unique. |
| `custom_completions_match_description_disabled_by_default` | keep | Default of `match_description`; unique. |
| `custom_completions_strip_ansi_from_values` | keep | ANSI in string values is stripped; unique. |
| `custom_completions_strip_ansi_from_record_values` | keep | Same for record values; the record path is separate code. |
| `custom_completions_wraps_builtin_commandline_complete` | keep | `commandline complete` wrapped by a completer; unique. |
| `custom_completions_wraps_builtin_commandline_complete_path` | keep | Same with a path argument; different site. |
| `command_argument_completions` | keep | 14 cases of subcommands vs arguments vs flags, with exact spans. Unique site logic. |
| `custom_completion_for_list_typed_argument` | keep | 6 cases: `list<string>@comp` flag values and positionals; unique shape. |
| `list_completions_defined_inline` | keep | `string@[cat dog]` literal list on a def. |
| `list_completions_extern` | redundant-with-list_completions_defined_inline | Same literal list on an `extern`; only the definition keyword differs. Fold into one rstest. |
| `list_completions_from_constant_and_allows_record` | keep | `string@$const` with record items; unique. |
| `list_completions_invalid_type` | keep | Asserts a parse error (`OperatorUnsupportedType`), not a completion. Belongs in nu-parser tests; leave until moved. |
| `parameter_completer_error_yields_no_suggestions` | keep | An erroring parameter completer declines instead of listing the directory; unique policy. |
| `a_bare_value_is_one_completion` | keep | 2 cases: a bare string or int returned by a completer is one candidate. |
| `parameter_completion_overrides_command_wide_completion` | keep | Precedence of parameter over `@complete`; unique. |
| `parameter_completer_receives_the_unified_input` | keep | Input record handed to a parameter completer; API contract. |
| `parameter_completions_are_narrowed_but_external_ones_are_not` | keep | Who filters (engine or completer); unique contract. |
| `extern_custom_completion` | keep | 15 cases on an `extern` with completers per positional and flag, incl. #16860 quoting. Unique. Case `long_flag1` appears twice (see case notes). |

## Interactive completers, workers and caching

| test | verdict | rationale |
|---|---|---|
| `non_interactive_completer_calling_a_picker_yields_no_suggestions` | keep | 5 cases (`input`, `input list`, `term query`...). Threading policy; revisit if the rewrite moves completers off the worker thread. |
| `the_interactive_attribute_decides_inline_or_worker` | keep | `@interactive` routing; user-visible attribute. |
| `interactive_completer_on_a_shorter_head_argument_runs_inline` | keep | Routing through the shorter-head reading. |
| `interactive_completer_reruns_after_an_empty_answer` | keep | Cancelled picker reruns on the next Tab; unique. |
| `interactive_completer_through_an_alias_runs_inline` | keep | Routing sees through aliases. |
| `interactive_command_wide_completer_runs_inline_at_a_flag_name` | keep | Routing at a flag name. |
| `external_completer_is_interactive_through_the_command_it_calls` | keep | Routing for external completer closures. |
| `an_interactive_completer_runs_once_per_line` | keep | Interactive answers are cached per line; cache semantics the properties do not model. |
| `a_cancelled_interactive_completer_offers_nothing` | keep | 2 cases (`error make`, `null`) of cancellation. |
| `a_cancelled_interactive_external_completer_offers_nothing` | keep | External flavor of the cancellation path. |
| `a_panicking_completer_does_not_unwind_the_engine` | keep | A panic inside a user completer is contained. Not covered by the no-panic property (the engine does not panic; the user's closure does). |
| `a_cancelled_interactive_answer_is_sticky_for_the_same_query` | keep | Sticky empty answer for the menu refresh; unique. |
| `fzf_esc_exit_130_interactive_completer_offers_nothing` | keep | Exit-130 cancel through a real process (unix only); overlaps in outcome with the cancel tests but exercises the exit-code path. |
| `the_text_after_the_cursor_never_reaches_the_completer` | keep | One cache entry serves every tail; related to but not covered by the narrowing property, which only completes at the line end. |
| `custom_completer_triggers_at_the_cursor` | keep | 4 cases: an external completer triggers wherever the cursor sits in an argument position. |
| `stale_file_completions_do_not_answer_a_flag_token` | keep | The property only asserts a used answer equals a fresh one; this test also asserts the warm cache *does* answer the path slot and that the flag token does *not* list the file. A coherent-but-wrong answer passes the property and fails this. |

## Stdlib, modules and `use`

| test | verdict | rationale |
|---|---|---|
| `dont_use_dotnu_completions` | keep | Where dotnu completion must not trigger. |
| `dotnu_completions` | keep | Large `use`/`source` path completion test with `NU_LIB_DIRS`; unique. |
| `module_name_completions` | keep | Issue #17021. |
| `dotnu_stdlib_completions` | keep | `use std/...` completions. |
| `exportable_completions` | keep | `use mod [a b]` exportable items. |
| `dotnu_completions_const_nu_lib_dirs` | keep | Constant `$NU_LIB_DIRS`. |

## External completer (`$env.config.completions.external`)

| test | verdict | rationale |
|---|---|---|
| `external_completer_error_falls_back_to_file_completion` | keep | An erroring external completer falls back to files. |
| `external_completer_trailing_space` | keep | Trailing space handling. |
| `external_completer_no_trailing_space` | keep | No trailing space handling. |
| `external_completer_pass_flags` | keep | Flags pass through to the external completer. |
| `external_completer_fallback` | keep | `null` falls back to files. |
| `external_completer_override_span` | keep | 5 cases of returned `span`; the external twin of `custom_completions_override_span` (subset of its cases, different code path). |
| `external_completer_override_display_value` | keep | Display override from an external completer. |
| `external_completer_sudo` | keep | Fallback to the external completer for `sudo` flags. |
| `external_completer_wraps_builtin_commandline_complete` | keep | Wrapping `commandline complete`. |
| `external_completer_bare_value` | keep | A bare value is one suggestion. |
| `external_completer_receives_the_unified_input` | keep | Input record of an external completer. |
| `a_completer_inside_a_closure_receives_the_whole_line` | keep | Buffer and place inside a closure. |
| `external_completer_receives_the_raw_line_with_aliases_unexpanded` | keep | Alias head reaches the completer as typed. |
| `external_completer_place_command_is_the_command_being_completed` | keep | 4 cases of `place.command` (#19016). |
| `legacy_zoxide_style_parameter_completer_receives_context_and_pos` | keep | Legacy `[context, pos]` compatibility. |
| `legacy_command_wide_completer_receives_spans` | keep | Legacy `[spans]` compatibility. |
| `legacy_fzf_style_external_completer_receives_spans` | keep | Legacy fzf `{|spans|}` compatibility. |
| `a_returned_span_is_clamped_to_the_buffer` | keep | Clamp and floor of a completer's returned span (#5127). The span property cannot see it: no world completer returns a bad span. |

## Command-wide completers (`@complete`)

| test | verdict | rationale |
|---|---|---|
| `command_wide_completion_external` | keep | `@complete external`. |
| `extern_external_argument_rest_completion` | keep | Rest argument of an extern through the external completer. |
| `command_wide_completion_sees_every_word_of_an_extern` | keep | Spans passed to a command-wide completer. |
| `command_wide_completion_external_skips_declared_flags` | keep | Declared flags excluded from the external answer. |
| `command_wide_completion_custom` | keep | 2 cases: explicit and implicit return (#18007). |
| `command_wide_completion_wrapped_untyped_equals_flag_value` | keep | `def --wrapped` with `--flag=value`. |
| `command_wide_completion_fallback` | keep | 2 cases (custom, external): fallback to file/flag completion. |
| `command_wide_completion_flag_completion` | keep | Command-wide answers next to declared flag names. |
| `wrapped_rest_completer_completes_flag_tokens` | keep | #19097. |
| `wrapped_rest_completer_chains_to_command_wide_on_flag_tokens` | keep | 3 cases: answers / contributes / declines. |
| `subcommand_vs_external_completer` | keep | Subcommand names vs the external completer, under `fuzzy`. |

## Builtin sites: external commands, `which`, `hide-env`

| test | verdict | rationale |
|---|---|---|
| `external_commands` | keep | `^` externals only. |
| `percent_completion_only_shows_builtins` | keep | `%cmd` sigil. |
| `percent_completion_includes_shadowed_builtin` | keep | `%cmd` with a shadowing def. |
| `external_commands_disabled` | keep | `external.enable = false`. |
| `which_command_completions` | keep | `which` completes internals and externals. |
| `which_command_quoted_completions` | keep | Quoted command names after `which`; an escaping case the round trip does not reach (command position, not files). |
| `hide_env_completions` | keep | Env var names after `hide-env`. |
| `unknown_command_completion` | keep | Arguments of an unknown command. |
| `sort_fuzzy_completions_in_alphabetical_order` | keep | `sort = alphabetical` under `fuzzy`. |

## Files and directories

| test | verdict | rationale |
|---|---|---|
| `file_completions` | keep | Separators, hidden files, `cd` not falling back to files; many platform branches. Unique. |
| `custom_command_rest_any_args_file_completions` | keep | `...rest` of `any` falls back to files. |
| `file_completions_with_mixed_separators` | keep | Windows only. |
| `partial_completions` | keep | Partial path segments (`pa/h` expands across `partial*` dirs). This is path-segment matching, not the `completions.partial` menu flag, so it stays unless the redesign drops multi-directory partial matching. |
| `partial_completion_with_dot_expansions` | keep | Same with `..` expansions. |
| `command_with_filecompletion` | keep | One rstest over `ls`, `open`, `rm`, `cp`, `save`, `touch` and `watch`: dirs, files, hidden entries and the `custom_completion.` prefix. Each command carries its own path annotation; the shared expectation pins that they agree. |
| `file_completion_quoted_match_indices` | keep | 4 cases: the exact quote style chosen for awkward names and `match_indices` on them. The round-trip property proves the quotes are correct, not which quote. |
| `folder_with_directorycompletions` | keep | `cd` directory-only completion. |
| `folder_with_directorycompletions_with_dots` | keep | Directory names with dots. |
| `folder_with_directorycompletions_with_three_trailing_dots` | keep | `...` path expansion; the property's known-bug reproduction touches the same area. |
| `folder_with_directorycompletions_do_not_collapse_dots` | keep | Dots are not collapsed. |
| `empty_directory_arg_slot_completes_directories_only` | keep | `directory`-typed slot offers directories only. |
| `filecompletions_triggers_after_cursor` | keep | File completion with text after the cursor. |
| `filecompletions_for_redirection_target` | keep | `o>` targets. |
| `exact_match` | keep | Exact-match rule for path components under `partial`; not the same as the exact-first law, which is about whole candidates. |
| `exact_match_case_insensitive` | keep | Case-insensitive exact matches on case-sensitive filesystems (non-macOS). |

## Flags, attributes, variables, cell paths, aliases, operators

| test | verdict | rationale |
|---|---|---|
| `flag_completions` | keep | Flag names of builtins. |
| `attribute_completions` | keep | `@` attribute names. |
| `attributable_completions` | keep | What follows an attribute (`def`, `extern`...). |
| `variables_completions` | keep | `$` completions: builtins, scopes, `$env`, `$nu`. |
| `local_variable_completion` | keep | Locals visible at the cursor. |
| `unlet_variable_current_stack_not_in_completions` | keep | Deleted variables, current stack. |
| `unlet_variable_parent_stack_not_in_completions` | keep | Deleted variables, parent stack (distinct lookup). |
| `unlet_variable_grandparent_stack_not_in_completions` | keep | Deleted variables, grandparent stack (distinct lookup). |
| `record_cell_path_completions` | keep | 6 cases of record cell paths. |
| `table_cell_path_completions` | keep | 6 cases of table cell paths. |
| `custom_value_cell_path_completions` | keep | Custom values' cell paths. |
| `quoted_cell_path_completions` | keep | Quoting of cell-path members; an escaping case outside the file round trip. |
| `alias_of_command_and_flags` | keep | Alias expansion for flags. |
| `alias_of_basic_command` | keep | Alias of a command. |
| `alias_of_another_alias` | keep | Alias chain. |
| `alias_offset_bug_7648` | keep | Asserts non-empty answers around an alias; the properties never assert non-emptiness. |
| `alias_offset_bug_7754` | keep | Same, with a pipe. |
| `operator_completions` | keep | Operators after an expression. |
| `cell_path_operator_completions` | keep | Operators after a cell path. |
| `assignment_operator_completions` | keep | Operators after an assignment target. |
| `cellpath_assignment_operator_completions` | keep | Operators after a cell-path assignment target. |
| `type_inferenced_operator_completions` | keep | `#[ignore]` (TODO: type inference); keep as the placeholder for the feature. |
| `clip_subcommands_show_before_and_after_use` | keep | `#[ignore]` (experimental option). |
| `suggestion_match_indices` | keep | 4 cases; the two `substring` cases now read as `fuzzy` (see the notes after the audit). |

## regressions.rs

| test | verdict | rationale |
|---|---|---|
| `file_completion_floors_a_cursor_inside_utf8` | keep | Asserts the engine floors a mid-character cursor and clamps an oversized one. The harness adapter floors first, so the properties never feed the engine such a cursor. |
| `file_command_completion_preserves_following_arguments` | keep | Replacing the command head keeps the arguments after it. |
| `interactive_multiword_command_still_replaces_the_typed_line` | keep | Span of a multi-word command under `@interactive`. |
| `file_completion_before_a_command_sigil_is_empty` | keep | Sigil site. |
| `file_completion_after_external_sigil_matches_only_the_typed_prefix` | keep | Sigil site. |
| `file_completion_after_builtin_sigil_preserves_scope_and_arguments` | keep | Sigil site. |
| `file_completion_for_wrapped_commands_ignores_the_untyped_suffix` | keep | Wrapped commands. |


## Changes after the audit

* The `substring` algorithm is now read as `fuzzy` (deprecated). `custom_completions_override_display_value` and `suggestion_match_indices` were ported to `fuzzy`, which orders the prefix match first and then by length; `customcompletions_override_options` overrides it with `prefix`.
* `fuzzy` is the default. The fixture engines (`new_engine`, `new_dotnu_engine`, `new_quote_engine`, `new_partial_engine`, `new_external_engine`) are set to `prefix`, which is what their tests were written for; `new_engine_helper` keeps the default.
* A needle with spaces matches word by word, so `subcommand_vs_external_completer` no longer expects `fod br` to find `food bar`.
* A quote the user opened is kept when the name needs quoting (`open 'test dir/` offers `'test dir/...'`, not a backtick word); a name that is safe bare stays bare.
