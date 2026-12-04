mod arg_value_completion;
mod base;
mod cache;
mod cell_path_completions;
mod command_completions;
mod completer;
mod completion_common;
mod completion_options;
pub(crate) mod condition;
mod custom_completions;
mod data;
pub(crate) mod declared;
mod delegation;
mod dotnu_completions;
pub(crate) mod host;
mod language;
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

pub(crate) use arg_value_completion::ArgValueCompletion;
pub(crate) use base::to_reedline_span;
pub(crate) use base::{ENV_VAR_SOURCE, HelpAt, HelpFor, Slot};
pub use base::{Origin, SemanticSuggestion};
pub(crate) use base::{Source, ask, ask_fallback};
pub(crate) use cache::CompletionCache;
pub use command_completions::CommandScope;
pub use completer::{CompletionEngine, NuCompleter};
pub(crate) use completer::{Context, pending_flag_value};
pub(crate) use completion_options::Candidates;
pub use completion_options::{CompletionOptions, MatchAlgorithm};
pub use custom_completions::DeclaredInputs;
pub use custom_completions::completion_source_is_active;
pub use custom_completions::flush_completion_warnings;
pub(crate) use custom_completions::{
    LegacyInputs, Returned, SpanClamp, bind_declared_inputs, catch_completion_panic,
    map_menu_completions, panic_to_shell_error, report,
};
pub(crate) use data::{evaluate_text, failure_of};
pub use declared::register_shipped_wrappers;
pub use nu_protocol::SuggestionKind;
pub use preview::preview_path;
pub(crate) use system::System;
pub(crate) use trace::{Fault, Trace};
pub(crate) use usage::{UsageIndex, history_reader};
