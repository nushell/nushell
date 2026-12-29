mod ansi;
mod base;
mod char_;
mod detect;
mod detect_columns;
mod detect_type;
mod encode_decode;
mod format;
mod guess_width;
mod parse;
mod split;
mod str_;

pub use ansi::{Ansi, AnsiLink, AnsiOpt, AnsiStrip};
pub use base::{
    DecodeBase32, DecodeBase32Hex, DecodeBase64, DecodeHex, EncodeBase32, EncodeBase32Hex,
    EncodeBase64, EncodeHex,
};
pub use char_::Char;
pub use detect::Detect;
pub use detect_columns::*;
pub use detect_type::*;
pub use encode_decode::*;
pub use format::*;
pub use parse::*;
pub use split::*;
pub use str_::*;
pub(crate) use str_::{ChunkWriter, Utf8Validator};

use nu_engine::CallExt;
use nu_protocol::{
    ShellError,
    engine::{Call, EngineState, Stack, StateWorkingSet},
};

// For handling the grapheme_cluster related flags on some commands.
// This ensures the error messages are consistent.
pub fn grapheme_flags(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<bool, ShellError> {
    check_grapheme_flags(call, |flag| call.has_flag(engine_state, stack, flag))
}

pub fn grapheme_flags_const(
    working_set: &StateWorkingSet,
    stack: &Stack,
    call: &Call,
) -> Result<bool, ShellError> {
    check_grapheme_flags(call, |flag| call.has_flag_const(working_set, stack, flag))
}

// A command only declares a subset of these flags. An undeclared flag reads as unset.
fn check_grapheme_flags(
    call: &Call,
    mut has_flag: impl FnMut(&str) -> Result<bool, ShellError>,
) -> Result<bool, ShellError> {
    if !has_flag("grapheme-clusters")? {
        return Ok(false);
    }

    for (name, short) in [("utf-8-bytes", 'b'), ("code-points", 'c'), ("chars", 'c')] {
        if has_flag(name)? {
            return Err(ShellError::IncompatibleParametersSingle {
                msg: format!(
                    "Incompatible flags: --grapheme-clusters (-g) and --{name} (-{short})"
                ),
                span: call.head,
            });
        }
    }
    Ok(true)
}
