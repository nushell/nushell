#![doc = include_str!("../README.md")]
#![cfg_attr(not(feature = "os"), allow(unused))]
#![cfg_attr(
    not(target_arch = "wasm32"),
    allow(
        clippy::disallowed_types,
        reason = "This file may be compiled as host build-script code while building the wasm target"
    )
)]

mod alias;
pub mod ast;
pub mod casing;
mod collection_columns;
mod completion;
pub mod config;
mod datetime;
pub mod debugger;
mod deprecation;
mod did_you_mean;
pub mod engine;
mod errors;
pub mod eval_const;
mod example;
mod extern_decl;
mod id;
pub mod ir;
mod last_result;
mod lev_distance;
mod module;
mod one_of;
pub mod parser_path;
mod pipeline;
#[cfg(feature = "plugin")]
mod plugin;
#[cfg(feature = "os")]
pub mod process;
mod signature;
pub mod span;
mod syntax_shape;
mod ty;
mod ty_relation;
mod type_alias;
mod value;

pub use alias::*;
pub use ast::unit::*;
pub use collection_columns::*;
pub use completion::*;
pub use config::*;
pub use datetime::{
    DateFormatError, DateParseError, DateTime, HumanTime, ParsedDate, SecondsFormat,
    parse_utc_offset, parse_zone_offset, time_locale, time_zone_named, with_zone_annotations,
};
pub use deprecation::*;
pub use did_you_mean::did_you_mean;
pub use engine::{
    ENV_VARIABLE_ID, IN_VARIABLE_ID, LAST_RESULT_VAR_NAME, LAST_VARIABLE_ID, NU_VARIABLE_ID,
};
pub use errors::*;
pub use example::*;
pub use extern_decl::*;
pub use id::*;
/// The date and time library behind [`DateTime`], re-exported so plugins use the same version.
pub use jiff;
pub use last_result::{
    block_is_bare_last_result, block_is_bare_last_result_with, truncate_list_item,
    truncate_value_to_budget, value_is_error_only,
};
pub use lev_distance::levenshtein_distance;
pub use module::*;
pub use one_of::*;
pub use pipeline::*;
#[cfg(feature = "plugin")]
pub use plugin::*;
/// The locale tables behind [`DateTime::format_localized`], re-exported for plugins.
pub use pure_rust_locales;
pub use signature::*;
pub use span::*;
pub use syntax_shape::*;
pub use ty::*;
pub use ty_relation::*;
pub use type_alias::*;
pub use value::*;

pub use nu_derive_value::*;

#[cfg(test)]
#[macro_use]
extern crate nu_test_support;

#[cfg(test)]
use nu_test_support::harness::main;
