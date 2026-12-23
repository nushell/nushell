#![allow(clippy::unwrap_used)]

mod commands;
pub(crate) mod completions;
mod display_output_hook;
#[cfg(unix)]
mod edit_special_files;
mod editor_owned_output;
mod highlight_use;
mod hints;
mod last_result;
mod validate_line;

#[macro_use]
extern crate nu_test_support;
use nu_test_support::harness::main;
