#![allow(clippy::unwrap_used)]

mod commands;
mod completions;
mod display_output_hook;
mod editor_owned_output;
mod highlight_use;
mod last_result;
mod pickle;
mod validate_line;

#[macro_use]
extern crate nu_test_support;
use nu_test_support::harness::main;
