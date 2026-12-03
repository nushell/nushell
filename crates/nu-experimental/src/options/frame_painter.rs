use crate::*;

/// Draw the prompt with reedline's frame painter instead of the streaming one.
///
/// The streaming painter clears the prompt area and prints prompt, buffer, hint and menu over it
/// on every repaint.
/// The frame painter lays the same content out into a grid of cells first, each with its place
/// on screen, its style and the part it belongs to, and writes the rows from that grid.
/// Clicks, the room for a menu and the cursor are read from the grid instead of being estimated.
///
/// It is on by default, so that it gets used.
/// Turning it off brings the streaming painter back, which is the one to compare against when
/// the prompt, a menu or the cursor is drawn wrong.
///
/// It only has an effect in the interactive REPL.
pub static FRAME_PAINTER: ExperimentalOption = ExperimentalOption::new(&FramePainter);

// No documentation needed here since this type isn't public.
// The static above provides all necessary details.
struct FramePainter;

impl ExperimentalOptionMarker for FramePainter {
    const IDENTIFIER: &'static str = "frame-painter";
    const DESCRIPTION: &'static str = "Draw the prompt with reedline's frame painter, which lays every cell out before writing it.";
    const STATUS: Status = Status::OptOut;
    const SINCE: Version = (0, 117, 1);
    // TODO: point this at the tracking issue once there is one.
    const ISSUE: u32 = 0;
}
