//! Representation of the engine state and many of the details that implement the scoping
mod argument;
mod bracket_table;
mod cached_file;
mod closure;
mod command;
mod completion_state;
mod description;
mod engine_state;
mod env_name;
mod error_handler;
mod job_output;
mod jobs;
pub mod named_flags;
mod overlay;
mod pattern_match;
mod prompt_state;
mod sequence;
mod signature_cache;
mod stack;
mod stack_out_dest;
mod state_delta;
mod state_working_set;
mod temp_files;
mod variable;

pub use bracket_table::BracketTable;
pub use cached_file::CachedFile;

/// The call that [`Command::run`] gets. Commands are compiled, so it's the compiled
/// [`ir::Call`](crate::ir::Call), and its arguments are on the [`Stack`].
pub use crate::ir::Call;
pub use argument::*;
pub use closure::*;
pub use command::*;
pub use completion_state::*;
pub use engine_state::*;
pub use env_name::*;
pub use error_handler::*;
pub use job_output::*;
pub use jobs::*;
pub use overlay::*;
pub use pattern_match::*;
pub use prompt_state::*;
pub use sequence::*;
pub use stack::*;
pub use stack_out_dest::*;
pub use state_delta::*;
pub use state_working_set::*;
pub use temp_files::*;
pub use variable::*;
