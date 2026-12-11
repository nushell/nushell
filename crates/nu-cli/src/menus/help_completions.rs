use crate::completions::ExampleIndex;
use nu_engine::documentation::{FormatterValue, HelpStyle, get_flags_section};
use nu_protocol::{Config, Span, engine::EngineState, levenshtein_distance};
use nu_utils::IgnoreCaseExt;
use reedline::{Completer, CompletionResult, Suggestion};
use std::{
    fmt::Write,
    sync::{Arc, OnceLock},
};

pub struct NuHelpCompleter {
    engine_state: Arc<EngineState>,
    config: Arc<Config>,
    help_style: Option<HelpStyle>,
}

impl NuHelpCompleter {
    pub fn new(engine_state: Arc<EngineState>, config: Arc<Config>) -> Self {
        Self {
            engine_state,
            config,
            help_style: None,
        }
    }

    fn completion_helper(&mut self, line: &str, pos: usize) -> Vec<Suggestion> {
        let folded_line = line.to_folded_case();

        let help_style = self.help_style.get_or_insert_with(|| {
            let mut help_engine = (*self.engine_state).clone();
            help_engine.set_editor_owned_output(true);
            let mut style = HelpStyle::default();
            style.update_from_config(&help_engine, &self.config, Span::unknown());
            style
        });

        let mut commands = self
            .engine_state
            .get_decls_sorted(false)
            .into_iter()
            .filter_map(|(_, decl_id)| {
                let decl = self.engine_state.get_decl(decl_id);
                (decl.name().to_folded_case().contains(&folded_line)
                    || decl.description().to_folded_case().contains(&folded_line)
                    || decl
                        .search_terms()
                        .into_iter()
                        .any(|term| term.to_folded_case().contains(&folded_line))
                    || decl
                        .extra_description()
                        .to_folded_case()
                        .contains(&folded_line))
                .then_some(decl)
            })
            .collect::<Vec<_>>();

        commands.sort_by_cached_key(|decl| levenshtein_distance(line, decl.name()));

        commands
            .into_iter()
            .map(|decl| {
                let mut long_desc = String::new();

                let description = decl.description();
                if !description.is_empty() {
                    long_desc.push_str(description);
                    long_desc.push_str("\n\n");
                }

                let extra_desc = decl.extra_description();
                if !extra_desc.is_empty() {
                    long_desc.push_str(extra_desc);
                    long_desc.push_str("\n\n");
                }

                let sig = decl.signature();
                let _ = write!(long_desc, "Usage:\n  > {}\n", sig.call_signature());

                if !sig.named.is_empty() {
                    long_desc.push_str(&get_flags_section(&sig, help_style, |v| match v {
                        FormatterValue::DefaultValue(value) => {
                            value.to_parsable_string(", ", &self.config)
                        }
                        FormatterValue::CodeString(text) => text.to_string(),
                    }))
                }

                if !sig.required_positional.is_empty()
                    || !sig.optional_positional.is_empty()
                    || sig.rest_positional.is_some()
                {
                    long_desc.push_str("\nParameters:\n");
                    for positional in &sig.required_positional {
                        let _ = writeln!(long_desc, "  {}: {}", positional.name, positional.desc);
                    }
                    for positional in &sig.optional_positional {
                        let _ = write!(
                            long_desc,
                            "  {}: {} (optional",
                            positional.name, positional.desc
                        );
                        if let Some(value) = &positional.default_value {
                            let _ = write!(
                                long_desc,
                                ", default: {}",
                                value.to_parsable_string(", ", &self.config),
                            );
                        }
                        let _ = writeln!(long_desc, ")");
                    }

                    if let Some(rest_positional) = &sig.rest_positional {
                        let _ = writeln!(
                            long_desc,
                            "  ...{}: {}",
                            rest_positional.name, rest_positional.desc
                        );
                    }
                }

                let extra: Vec<String> = decl
                    .examples()
                    .iter()
                    .map(|example| example.example.replace("\r\n", "\n"))
                    .collect();

                Suggestion {
                    value: decl.name().into(),
                    description: Some(long_desc),
                    extra: Some(extra),
                    span: reedline::Span {
                        start: pos.saturating_sub(line.len()),
                        end: pos,
                    },
                    ..Suggestion::default()
                }
            })
            .collect()
    }
}

impl Completer for NuHelpCompleter {
    fn complete(&mut self, line: &str, pos: usize) -> CompletionResult {
        // Help completions are computed synchronously, so results are always final.
        CompletionResult::fresh(self.completion_helper(line, pos))
    }
}

/// Fuzzy completer of the examples of every command, backing `help_menu` when configured with
/// `layout: "panel"`.
pub struct NuExampleCompleter {
    engine_state: Arc<EngineState>,
    index: OnceLock<Arc<ExampleIndex>>,
}

impl NuExampleCompleter {
    pub fn new(engine_state: Arc<EngineState>) -> Self {
        Self {
            engine_state,
            index: OnceLock::new(),
        }
    }
}

impl Completer for NuExampleCompleter {
    fn complete(&mut self, line: &str, pos: usize) -> CompletionResult {
        let index = self
            .index
            .get_or_init(|| ExampleIndex::of(&self.engine_state));
        CompletionResult::fresh(index.search(line, pos))
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use rstest::rstest;

    #[rstest]
    // `whoam` only matches the name `whoami`, so help text elsewhere can't change the result.
    #[case("whoam", 3, 8, &["whoami"])]
    #[case("hash", 1, 5, &["hash", "hash md5", "hash sha256", "hash sha512"])]
    #[case("into f", 0, 6, &["into float", "into filesize"])]
    #[case("into nonexistent", 0, 16, &[])]
    fn test_help_completer(
        #[case] line: &str,
        #[case] start: usize,
        #[case] end: usize,
        #[case] expected: &[&str],
    ) {
        let engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        let config = engine_state.get_config().clone();
        let mut completer = NuHelpCompleter::new(engine_state.into(), config);
        let completion = completer.complete(line, end);
        let suggestions = completion.suggestions();

        assert_eq!(
            expected.len(),
            suggestions.len(),
            "expected {:?}, got {:?}",
            expected,
            suggestions
                .iter()
                .map(|s| s.value.clone())
                .collect::<Vec<_>>()
        );

        for (exp, actual) in expected.iter().zip(suggestions) {
            assert_eq!(exp, &actual.value);
            assert_eq!(reedline::Span::new(start, end), actual.span);
            if let Some(desc) = &actual.description {
                assert!(
                    !desc.contains('\r'),
                    "help description must not contain carriage returns: {desc:?}"
                );
            }
            if let Some(extra) = &actual.extra {
                for ex in extra {
                    assert!(
                        !ex.contains('\r'),
                        "help example must not contain carriage returns: {ex:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn help_menu_text_has_no_carriage_returns() {
        let engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        let config = engine_state.get_config().clone();
        let mut completer = NuHelpCompleter::new(engine_state.into(), config);
        // An empty query matches every command.
        let completion = completer.complete("", 0);
        for s in completion.suggestions() {
            let desc = s.description.as_deref().unwrap_or_default();
            assert!(!desc.contains('\r'), "{}: {desc:?}", s.value);
            for ex in s.extra.iter().flatten() {
                assert!(!ex.contains('\r'), "{}: {ex:?}", s.value);
            }
        }
    }

    #[test]
    fn help_example_index_has_no_carriage_returns() {
        let engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        let mut completer = NuExampleCompleter::new(engine_state.into());
        let result = completer.complete("", 0);
        let items = result.suggestions();
        assert!(!items.is_empty());
        for item in items {
            let description = item.description.as_deref().unwrap_or_default();
            assert!(!item.value.contains('\r'), "{:?}", item.value);
            assert!(
                !description.contains('\r'),
                "{}: {description:?}",
                item.value
            );
        }
    }

    #[test]
    fn shadowed_ansi_routes_output_and_caches_help_style() {
        use nu_parser::parse;
        use nu_protocol::{Value, engine::StateWorkingSet};

        let mut engine_state = crate::add_cli_context(nu_command::add_shell_command_context(
            nu_cmd_lang::create_default_context(),
        ));
        engine_state.add_env_var(
            "PWD".into(),
            Value::test_string(
                std::env::current_dir()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            ),
        );
        {
            let mut working_set = StateWorkingSet::new(&engine_state);
            let _ = parse(
                &mut working_set,
                None,
                b"def ansi [color: any] { print 'shadowed'; '' }",
                false,
            );
            assert!(
                working_set.parse_errors.is_empty(),
                "parse errors: {:?}",
                working_set.parse_errors
            );
            engine_state.merge_delta(working_set.render()).unwrap();
        }

        let mut config = Config::default();
        config
            .color_config
            .insert("shape_string".into(), Value::test_string("green"));
        let config = Arc::new(config);
        let engine_state = Arc::new(engine_state);
        engine_state.job_output.hold_for_test();

        let mut completer = NuHelpCompleter::new(Arc::clone(&engine_state), config);
        let _ = completer.complete("whoam", 5);
        let first = engine_state.job_output.drain();
        assert!(
            first
                .as_deref()
                .is_some_and(|out| out.contains("shadowed\n")),
            "expected shadowed ansi output in job_output, got {first:?}"
        );

        // Second completion reuses the cached HelpStyle without re-running `ansi`.
        let _ = completer.complete("whoam", 5);
        assert_eq!(engine_state.job_output.drain(), None);
    }
}
