mod arg_value_completion;
mod attribute_completions;
mod base;
mod cell_path_completions;
mod command_completions;
mod completer;
mod completion_common;
mod completion_options;
mod custom_completions;
mod directory_completions;
mod dotnu_completions;
mod env_var_completions;
mod exportable_completions;
mod fact_completions;
mod file_completions;
mod flag_completions;
mod operator_completions;
mod overlay_completions;
mod static_completions;
mod variable_completions;

pub use arg_value_completion::ArgValueCompletion;
pub use attribute_completions::{AttributableCompletion, AttributeCompletion};
pub(crate) use base::to_reedline_span;
pub use base::{Completer, Fetched, SemanticSuggestion};
pub use cell_path_completions::CellPathCompletion;
pub use command_completions::{CommandCompletion, CommandScope};
pub(crate) use completer::{Buffer, Context, NarrowingCache, pending_flag_value};
pub use completer::{CompletionEngine, NuCompleter};
pub use completion_options::{CompletionOptions, MatchAlgorithm, NuMatcher};
pub use custom_completions::DeclaredInputs;
pub use custom_completions::completion_source_is_active;
pub use custom_completions::flush_completion_warnings;
pub(crate) use custom_completions::{
    LegacyInputs, Returned, SpanClamp, bind_declared_inputs, catch_completion_panic,
    map_value_completions, panic_to_shell_error, report,
};
pub use directory_completions::DirectoryCompletion;
pub use dotnu_completions::DotNuCompletion;
pub use env_var_completions::EnvVarCompletion;
pub use exportable_completions::ExportableCompletion;
pub use fact_completions::{ColumnCompletion, ProcessCompletion};
pub use file_completions::FileCompletion;
pub use flag_completions::FlagCompletion;
pub use nu_protocol::SuggestionKind;
pub use operator_completions::OperatorCompletion;
pub use overlay_completions::OverlayCompletion;
pub use static_completions::StaticCompletion;
pub use variable_completions::VariableCompletion;
