use crate::*;

/// Draw the prompt with reedline's frame painter instead of the streaming one.
///
/// The frame painter is the only painter reedline has left, so this option has no effect anymore.
pub static FRAME_PAINTER: ExperimentalOption = ExperimentalOption::new(&FramePainter);

// No documentation needed here since this type isn't public.
// The static above provides all necessary details.
struct FramePainter;

impl ExperimentalOptionMarker for FramePainter {
    const IDENTIFIER: &'static str = "frame-painter";
    const DESCRIPTION: &'static str = "Draw the prompt with reedline's frame painter, which lays every cell out before writing it.";
    const STATUS: Status = Status::DeprecatedDefault;
    const SINCE: Version = (0, 117, 1);
    const ISSUE: u32 = 19722;
}
