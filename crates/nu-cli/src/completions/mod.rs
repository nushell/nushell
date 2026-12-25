mod arg_value_completion;
mod base;
mod cache;
mod cell_path_completions;
mod command_completions;
mod command_help;
pub(crate) mod completer;
mod completion_common;
mod completion_options;
pub(crate) mod condition;
mod custom_completions;
mod data;
pub(crate) mod declared;
mod delegation;
mod dotnu_completions;
mod examples;
pub(crate) mod host;
mod language;
pub(crate) mod on_demand;
mod operator_completions;
mod preview;
pub mod quote;
pub mod rank;
mod records;
mod sources;
mod system;
pub(crate) mod tables;
mod taking;
mod trace;
mod usage;

/// The stack of a thread that parses or evaluates a line. Reading and evaluating recurse for each
/// level of nesting, and a line deep enough to overflow the default 2 MiB stack aborts the
/// process, which no panic guard can catch.
pub(crate) const EVALUATION_STACK_SIZE: usize = 32 * 1024 * 1024;

pub(crate) use arg_value_completion::{ArgValueCompletion, keywords_of};
pub(crate) use base::to_reedline_span;
pub use base::{Detail, Origin, SemanticSuggestion};
pub(crate) use base::{ENV_VAR_SOURCE, HelpAt, Kinds, Slot, kind_name};
pub(crate) use base::{Source, ask, ask_as};
pub(crate) use cache::CompletionCache;

/// Have completion fetch again what it kept: the rows of every source and the answers of
/// completers. A menu opened by a binding that says `refresh: true` does this as it opens, and
/// shows the rows kept until new ones come.
pub(crate) fn refresh_kept(engine_state: &nu_protocol::engine::EngineState) {
    tables::table_cache(engine_state).invalidate();
    CompletionCache::of_session(engine_state).forget_answers();
}
pub use command_completions::CommandScope;
pub(crate) use completer::Context;
pub use completer::{CompletionEngine, NuCompleter};
pub(crate) use completer::{TerminalTaken, block_is_interactive};
pub(crate) use completion_options::Candidates;
pub use completion_options::{CompletionOptions, MatchAlgorithm};
pub use custom_completions::DeclaredInputs;
pub(crate) use custom_completions::{
    LegacyInputs, Returned, Spacing, SpanClamp, bind_declared_inputs, catch_completion_panic,
    map_value_completions, panic_to_shell_error, report,
};
pub use custom_completions::{completion_source_is_active, flush_completion_warnings};
pub(crate) use data::evaluate_text;
pub(crate) use examples::ExamplesCompleter;
pub(crate) use nu_completion::Order;
pub use nu_protocol::SuggestionKind;
pub use on_demand::Loaded;
pub use preview::preview_path;
pub(crate) use preview::{Late, Previews};
pub(crate) use system::System;
pub(crate) use trace::{Fault, Trace};
pub(crate) use usage::history_reader;
