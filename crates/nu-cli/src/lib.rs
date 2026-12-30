#![doc = include_str!("../README.md")]
#![cfg_attr(test, allow(clippy::unwrap_used))]

mod commands;
mod completion_panel;
mod completions;
mod config_files;
mod eval_cmds;
mod eval_file;
mod hints;
mod last_result;
mod menus;
mod prompt;
mod prompt_update;
#[cfg(all(test, unix))]
mod pty_harness;
mod reedline_config;
mod repl;
mod signature_help;
mod startup_context;
mod status_line;
mod syntax_highlight;
mod syntax_layout;
mod util;
mod validation;

pub use commands::add_cli_context;
pub use completions::{
    CompletionEngine, Detail, Loaded, NuCompleter, Origin, SemanticSuggestion, SuggestionKind,
    completion_source_is_active, preview_path, quote, rank,
};
pub use config_files::{
    DEFAULT_PROMPTS, eval_config_contents, eval_config_contents_with_kind, eval_default_prompts,
};
pub use eval_cmds::{EvaluateCommandsOpts, evaluate_commands};
pub use eval_file::{evaluate_file, evaluate_stdin_script};
pub use hints::NuHinter;
pub use menus::NuHelpCompleter;
pub use prompt::NushellPrompt;
pub use prompt_update::update_prompt;
pub use reedline_config::{KeybindingsMode, create_keybindings};
pub use repl::evaluate_repl;
pub use signature_help::{ActiveCall, SignatureLabel, find_active_call};
pub use startup_context::{StartupFileKind, StartupLoadContext, report_startup_file_not_found};
pub use syntax_highlight::NuHighlighter;
pub use util::{end_if_stdout_is_closed, eval_source, gather_parent_env_vars};
pub use validation::NuValidator;

#[cfg(feature = "plugin")]
pub use config_files::add_plugin_file;
#[cfg(feature = "plugin")]
pub use config_files::read_plugin_file;

#[cfg(test)]
#[macro_use]
extern crate nu_test_support;

#[cfg(test)]
use nu_test_support::harness::main;
