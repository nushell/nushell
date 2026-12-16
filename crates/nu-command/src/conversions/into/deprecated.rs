use nu_engine::command_prelude::*;
use nu_protocol::{DeprecationEntry, DeprecationType, ReportMode};

/// Deprecated `into ...` spelling of a `cast ...` command.
///
/// The `into` family of commands was renamed to `cast` to make it easier to tell apart
/// from the `to` family of format commands. This wrapper keeps the old names working
/// while reporting a deprecation warning that points to the new name.
#[derive(Clone)]
pub struct DeprecatedInto<C> {
    inner: C,
    name: String,
}

impl<C: Command + Clone> DeprecatedInto<C> {
    pub fn new(inner: C) -> Self {
        debug_assert!(
            inner.name().starts_with("cast"),
            "`{}` is not a `cast` command",
            inner.name()
        );
        let name = inner.name().replacen("cast", "into", 1);
        Self { inner, name }
    }
}

impl<C: Command + Clone> Command for DeprecatedInto<C> {
    fn name(&self) -> &str {
        &self.name
    }

    fn signature(&self) -> Signature {
        let mut signature = self.inner.signature();
        signature.name = self.name.clone();
        signature.allow_variants_without_examples(true)
    }

    fn description(&self) -> &str {
        self.inner.description()
    }

    fn extra_description(&self) -> &str {
        self.inner.extra_description()
    }

    fn search_terms(&self) -> Vec<&str> {
        self.inner.search_terms()
    }

    fn is_const(&self) -> bool {
        self.inner.is_const()
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.inner.run(engine_state, stack, call, input)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.inner.run_const(working_set, stack, call, input)
    }

    fn deprecation_info(&self) -> Vec<DeprecationEntry> {
        vec![DeprecationEntry {
            ty: DeprecationType::Command,
            report_mode: ReportMode::FirstUse,
            since: Some("0.118.0".into()),
            expected_removal: None,
            help: Some(format!("Use `{}` instead.", self.inner.name())),
        }]
    }
}
