mod binary;
mod bool;
mod byte_stream;
mod chars;
mod float;
mod int;
mod pass;
mod random_;
mod uuid;

use nu_engine::CallExt;
use nu_protocol::{
    ShellError, Span,
    engine::{Call, EngineState, Stack},
    shell_error::generic::GenericError,
};
use rand::SeedableRng;
use rand_chacha::ChaCha8Rng;

pub use self::binary::RandomBinary;
pub use self::bool::RandomBool;
pub use self::chars::RandomChars;
pub use self::float::RandomFloat;
pub use self::int::RandomInt;
pub use self::pass::RandomPass;
pub use self::uuid::RandomUuid;
pub use random_::Random;

/// Construct a deterministic [`ChaCha8Rng`] from an `i64` seed.
pub(super) fn seeded_rng(seed: i64) -> ChaCha8Rng {
    ChaCha8Rng::seed_from_u64(seed.cast_unsigned())
}

/// Construct an RNG from an optional `--seed` flag, falling back to `rand::rng()`.
pub(super) fn rng(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<Box<dyn rand::Rng>, ShellError> {
    Ok(match call.get_flag::<i64>(engine_state, stack, "seed")? {
        Some(seed) => Box::new(seeded_rng(seed)),
        None => Box::new(rand::rng()),
    })
}

/// The error for a range with no number between its ends to pick, like `5..1`. `span` is the
/// range's.
fn empty_range_error(span: Span) -> ShellError {
    ShellError::Generic(
        GenericError::new("No number to pick", "this range holds no numbers", span)
            .with_code("nu::shell::empty_range")
            .with_help(
                "Ranges count up, so a range whose end is below its start, like `5..1`, is empty, \
             and so is one that stops before its start, like `5..<5`.",
            ),
    )
}
