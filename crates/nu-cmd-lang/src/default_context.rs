use crate::*;
use nu_protocol::engine::{EngineState, StateWorkingSet};

pub fn create_default_context() -> EngineState {
    let engine_state = EngineState::new();
    add_default_context(engine_state)
}

pub fn add_default_context(mut engine_state: EngineState) -> EngineState {
    let delta = {
        let mut working_set = StateWorkingSet::new(&engine_state);

        macro_rules! bind_command {
            ( $( $command:expr ),* $(,)? ) => {
                $( working_set.add_decl(Box::new($command)); )*
            };
        }

        // Core
        bind_command! {
            Alias,
            Attr,
            AttrAlias,
            AttrAtMostOne,
            AttrBundle,
            AttrCategory,
            AttrComplete,
            AttrCompleteExternal,
            AttrDeprecated,
            AttrExample,
            AttrExpand,
            AttrInteractive,
            AttrGlobal,
            AttrLastWins,
            AttrNoTerminator,
            AttrOptionsFirst,
            AttrPrefix,
            AttrRefresh,
            AttrRequires,
            AttrSearchTerms,
            AttrStructured,
            Break,
            Collect,
            Const,
            Continue,
            Def,
            Describe,
            Do,
            Echo,
            Error,
            ErrorMake,
            ExportAlias,
            ExportCommand,
            ExportConst,
            ExportDef,
            ExportExtern,
            ExportUse,
            ExportModule,
            ExportTypeKeyword,
            Extern,
            For,
            Hide,
            HideEnv,
            If,
            Ignore,
            Overlay,
            OverlayUse,
            OverlayList,
            OverlayNew,
            OverlayHide,
            Let,
            Loop,
            Match,
            Module,
            Mut,
            Return,
            Scope,
            ScopeAliases,
            ScopeCommands,
            ScopeEngineStats,
            ScopeExterns,
            ScopeModules,
            ScopeVariables,
            Try,
            TypeKeyword,
            Use,
            Version,
            While,
        };

        working_set.render()
    };

    if let Err(err) = engine_state.merge_delta(delta) {
        eprintln!("Error creating default context: {err:?}");
    }

    engine_state
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn added_command_examples() -> nu_test_support::Result {
        let mut t = nu_test_support::test();
        t.examples(Alias)?;
        t.examples(Attr)?;
        t.examples(AttrCategory)?;
        t.examples(AttrDeprecated)?;
        t.examples(AttrExample)?;
        t.examples(AttrInteractive)?;
        t.examples(AttrSearchTerms)?;
        t.examples(AttrStructured)?;
        t.examples(Break)?;
        t.examples(Continue)?;
        t.examples(Error)?;
        t.examples(ErrorMake)?;
        t.examples(ExportCommand)?;
        t.examples(ExportAlias)?;
        t.examples(ExportConst)?;
        t.examples(ExportDef)?;
        t.examples(ExportExtern)?;
        t.examples(ExportUse)?;
        t.examples(Extern)?;
        t.examples(HideEnv)?;
        t.examples(Overlay)?;
        t.examples(OverlayList)?;
        t.examples(Return)?;
        t.examples(Scope)?;
        Ok(())
    }
}
