use std::ops::Deref;

use nix::libc::mode_t;
use nu_engine::command_prelude::*;

/// Wraps umask::Mode, providing conversions to and from mode_t regardless of its
/// size.
//
// The nix::sys::stat::Mode struct (used for setting the umask) only provides
// conversions to and from nix::libc::mode_t, the size of which is
// platform-dependant. However, umask::Mode (used for parsing and formatting)
// only provides conversions for u32, which causes problems on platforms where
// mode_t is u16.
struct Mode(umask::Mode);

impl Deref for Mode {
    type Target = umask::Mode;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<Mode> for mode_t {
    #[allow(clippy::unnecessary_cast)]
    fn from(mode: Mode) -> Self {
        // This is "u32 as u16" or "u32 as u32", depending on platform.
        u32::from(mode.0) as mode_t
    }
}

impl From<mode_t> for Mode {
    #[allow(clippy::unnecessary_cast)]
    fn from(value: mode_t) -> Self {
        // This is "u16 as u32" or "u32 as u32", depending on platform.
        Self((value as u32).into())
    }
}

#[derive(Clone)]
pub struct UMask;

impl Command for UMask {
    fn name(&self) -> &str {
        "umask"
    }

    fn description(&self) -> &str {
        "Get or set default file creation permissions."
    }

    fn extra_description(&self) -> &str {
        "When setting a new mask, the previous mask will be returned."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["permissions", "create", "file", "directory", "folder"]
    }

    fn signature(&self) -> Signature {
        Signature::build("umask")
            .input_output_types(vec![(Type::Nothing, Type::String)])
            .optional(
                "permissions",
                SyntaxShape::String,
                "The permissions to set on created files.",
            )
            .category(Category::Platform)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let maybe_perms_val = call.opt::<Spanned<String>>(engine_state, stack, 0)?;

        let prev_mask_bits = if let Some(perms_val) = maybe_perms_val {
            let perms = Mode(
                perms_val
                    .item
                    .parse()
                    .map_err(|err| ShellError::IncorrectValue {
                        msg: format!("Invalid mode: {0}.", err),
                        val_span: perms_val.span,
                        call_span: call.head,
                    })?,
            );

            // The `umask` syscall wants the bits to mask *out*, not *in*, so
            // the mask needs inverted before passing it in.
            let mask_bits = 0o777 ^ mode_t::from(perms);

            let mask =
                nix::sys::stat::Mode::from_bits(mask_bits).ok_or(ShellError::IncorrectValue {
                    // Can't happen? The umask crate shouldn't ever set bits
                    // which the nix crate doesn't recognize.
                    msg: "Invalid mask; unrecognized permission bits.".into(),
                    val_span: perms_val.span,
                    call_span: call.head,
                })?;

            let _guard = lock_umask();
            nix::sys::stat::umask(mask).bits()
        } else {
            get_umask() as mode_t
        };

        // The `umask` syscall wants the bits to mask *out*, not *in*, so
        // the old mask needs uninverted before outputting it.
        let prev_perms = Mode::from(0o777 ^ prev_mask_bits);

        Ok(Value::string(prev_perms.to_string(), call.head).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Print the current file creation mask.",
                example: "umask",
                result: None,
            },
            Example {
                description: "Keep new files private to you, confirm the mask, and restore the old one.",
                example: "let old = (umask); umask rwx------; let now = (umask); umask $old; $now",
                result: Some(Value::test_string("rwx------")),
            },
            Example {
                description: "Let group members write to new files, confirm the mask, and restore the old one.",
                example: "let old = (umask); umask rwxrwx---; let now = (umask); umask $old; $now",
                result: Some(Value::test_string("rwxrwx---")),
            },
            Example {
                description: "Use the usual 022 mask, confirm it, and restore the old one.",
                example: "let old = (umask); umask rwxr-xr-x; let now = (umask); umask $old; $now",
                result: Some(Value::test_string("rwxr-xr-x")),
            },
        ]
    }
}

/// Serializes the `umask` command's writes with [`get_umask`].
///
/// Reading the umask means setting it to 0 and back, so a write that lands in between reports
/// 0 as the previous mask and is then undone. uucore's `get_umask` has a lock of its own, but
/// it is private, so setting the mask can't take it. That leaves one gap: the uutils commands
/// (`cp`, `mkdir`) read the umask under uucore's lock alone and can still race a write.
fn lock_umask() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| {
        log::warn!("umask lock poisoned. Recovering.");
        poisoned.into_inner()
    })
}

/// Returns the umask for the current process.
pub fn get_umask() -> u32 {
    let _guard = lock_umask();
    uucore::mode::get_umask()
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(UMask)
    }
}
