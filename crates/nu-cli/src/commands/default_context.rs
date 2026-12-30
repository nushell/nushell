use crate::commands::*;
use nu_protocol::engine::{EngineState, StateWorkingSet};

pub fn add_cli_context(mut engine_state: EngineState) -> EngineState {
    let delta = {
        let mut working_set = StateWorkingSet::new(&engine_state);

        macro_rules! bind_command {
            ( $( $command:expr ),* $(,)? ) => {
                $( working_set.add_decl(Box::new($command)); )*
            };
        }

        bind_command! {
            Abbreviations,
            AbbreviationsList,
            Commandline,
            CommandlineComplete,
            CommandlineEdit,
            CommandlineGetCursor,
            CommandlineGetSelection,
            CommandlineSetCursor,
            CommandlineSetPrompt,
            DebugComplete,
            History,
            Keybindings,
            KeybindingsDefault,
            KeybindingsList,
            KeybindingsListen,
            NuHighlight,
            Print,
        };

        #[cfg(feature = "sqlite")]
        bind_command! {
            HistoryImport,
            HistorySession
        };

        working_set.render()
    };

    if let Err(err) = engine_state.merge_delta(delta) {
        eprintln!("Error creating CLI command context: {err:?}");
    }

    engine_state
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::DeclId;

    #[test]
    fn examples_give_what_they_say() {
        let engine = add_cli_context(EngineState::new());
        let failed: Vec<_> = (0..engine.num_decls())
            .map(|id| engine.get_decl(DeclId::new(id)))
            .filter_map(|command| {
                nu_test_support::test()
                    .examples_of(command, |_| false)
                    .err()
            })
            .collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }
}
