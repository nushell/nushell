mod arg_value_completion;
mod attribute_completions;
mod base;
mod cache;
mod cell_path_completions;
mod command_completions;
mod command_help;
mod completer;
mod completion_common;
mod completion_options;
pub(crate) mod condition;
mod config_docs;
mod custom_completions;
mod data;
mod delegation;
mod dotnu_completions;
mod env_var_completions;
mod examples;
mod exportable_completions;
mod flag_completions;
mod operator_completions;
mod piped;
mod placeholder;
mod preview;
pub mod quote;
pub mod rank;
mod records;
mod static_completions;
mod system;
mod taking;
mod tldr;
mod trace;
mod usage;
mod variable_completions;

/// The stack of a thread that parses or evaluates a line. Reading and evaluating recurse for each
/// level of nesting, and a line deep enough to overflow the default 2 MiB stack aborts the
/// process, which no panic guard can catch.
pub(crate) const EVALUATION_STACK_SIZE: usize = 32 * 1024 * 1024;

pub(crate) use arg_value_completion::ArgValueCompletion;
pub(crate) use base::to_reedline_span;
pub(crate) use base::{Detail, Details, ENV_VAR_SOURCE, HelpAt, HelpFor, Slot, kind_name};
pub use base::{Origin, SemanticSuggestion};
pub(crate) use base::{Source, ask, ask_fallback};
pub(crate) use cache::CompletionCache;
pub use command_completions::CommandScope;
pub use completer::{CompletionEngine, NuCompleter};
pub(crate) use completer::{Context, find_flag, has_marker, pending_flag_value};
pub(crate) use completion_options::Candidates;
pub use completion_options::{CompletionOptions, MatchAlgorithm};
pub use custom_completions::DeclaredInputs;
pub use custom_completions::completion_source_is_active;
pub use custom_completions::flush_completion_warnings;
pub(crate) use custom_completions::{
    LegacyInputs, Returned, SpanClamp, bind_declared_inputs, catch_completion_panic,
    map_value_completions, panic_to_shell_error, report,
};
pub(crate) use data::{evaluate_text, failure_of};
pub(crate) use examples::{Index as ExampleIndex, preview as example_preview};
pub(crate) use flag_completions::TAKES;
pub use nu_protocol::SuggestionKind;
pub(crate) use preview::cut;
pub use preview::preview_path;
pub(crate) use system::System;
pub(crate) use trace::{Fault, Trace};
pub(crate) use usage::{UsageIndex, history_reader};
