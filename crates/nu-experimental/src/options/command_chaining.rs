use crate::*;

/// Enable the `&&` and `||` operators between commands.
///
/// `a && b` runs `b` only if `a` didn't fail, and `a || b` runs `b` only if `a` failed.
pub static COMMAND_CHAINING: ExperimentalOption = ExperimentalOption::new(&CommandChaining);

struct CommandChaining;

impl ExperimentalOptionMarker for CommandChaining {
    const IDENTIFIER: &'static str = "command-chaining";
    const DESCRIPTION: &'static str = "Connect commands with `&&` and `||`. `a && b` runs `b` only if `a` didn't fail, like `a; b`. `a || b` runs `b` only if `a` failed, like `try { a } catch { b }`. Conditions still use `and` and `or`.";
    const STATUS: Status = Status::OptIn;
    const SINCE: Version = (0, 118, 1);
    const ISSUE: u32 = 20138;
}
