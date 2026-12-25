//! The completion suite.
//!
//! - [`shell`]: a shell to ask, and what it answered. A test names a line and what it offers.
//! - [`laws`]: what holds of every answer, so that it can be asked of any line.
//! - [`corpus`]: real Nushell code, for [`real_code`] to ask the laws of and to check that what
//!   people wrote is what completion offers.
//! - [`history`]: what was run before, which the order of what is offered and the hints are of.

#![allow(
    non_snake_case,
    reason = "rstest names the cases of `#[values]` after their text"
)]

pub mod corpus;
pub mod history;
pub mod laws;
pub mod shell;

mod arguments;
mod columns;
mod completer;
mod conditions;
mod data;
mod delegated;
mod files;
mod freshness;
mod grammar;
mod odd_lines;
mod paths;
mod programs;
mod providers;
mod ranking;
mod real_code;
mod records;
mod repairs;
mod sessions;
mod settings;
mod sites;
mod spelling;
mod system;
mod taking;
mod wrappers;
