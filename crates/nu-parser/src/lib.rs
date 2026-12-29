#![doc = include_str!("../README.md")]
pub mod cursor;
mod deparse;
mod exportable;
mod flatten;
pub mod flow;
mod known_external;
mod lex;
mod lex_once;
mod lite_parser;
mod literal;
mod parse_alias;
mod parse_bindings;
mod parse_calls;
mod parse_captures_compile;
mod parse_def;
mod parse_expressions;
mod parse_helpers;
mod parse_keywords;
mod parse_literals;
mod parse_module;
mod parse_patterns;
mod parse_pipelines;
mod parse_sequence;
mod parse_shape_specs;
mod parse_signatures;
mod parse_source;
mod parse_type_alias;
mod parser;
mod script_args;
mod type_check;

pub use deparse::escape_for_script_arg;
pub use flatten::{
    FlatShape, FlattenedBlock, flatten_block, flatten_block_with_externs, flatten_expression,
    flatten_pipeline, flatten_pipeline_element,
};
pub use known_external::{KnownExternal, StructuredOutput};
pub use lex::{
    Ending, LexState, Token, TokenContents, ending, lex, lex_n_tokens, lex_signature,
    lex_with_delimiter_pairs,
};
pub use lite_parser::{LiteBlock, LiteCommand, lite_parse};
pub use nu_protocol::parser_path::*;
pub use parse_keywords::*;
pub use parse_sequence::{WorkingSetCatalog, head_stem};
pub use parse_shape_specs::{BUILTIN_TYPE_NAMES, table_columns, table_named};

pub use parser::{
    DURATION_UNIT_GROUPS, is_math_expression_like, operator_from_bytes, parse, parse_block,
    parse_expression, parse_external_call, parse_fresh, parse_shorter_head_reading,
    parse_unit_value, trim_quotes, trim_quotes_str, unescape_unquote_string,
};
pub use script_args::unquote_data;
pub use type_check::math_result_type;
