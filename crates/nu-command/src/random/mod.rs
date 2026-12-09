mod binary;
mod bool;
mod byte_stream;
mod chars;
mod float;
mod int;
mod pass;
mod random_;
mod uuid;

use nu_protocol::{ShellError, Span, shell_error::generic::GenericError};

pub use self::binary::RandomBinary;
pub use self::bool::RandomBool;
pub use self::chars::RandomChars;
pub use self::float::RandomFloat;
pub use self::int::RandomInt;
pub use self::pass::RandomPass;
pub use self::uuid::RandomUuid;
pub use random_::Random;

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
