use crate::*;

/// Draw the prompt with reedline's frame painter instead of the streaming one.
///
/// The streaming painter clears the prompt area and prints prompt, buffer, hint and menu over it
/// on every repaint.
/// The frame painter lays the same content out into a grid of cells first, compares it with the
/// grid of the last paint and sends only the cells that differ.
///
/// This selects the first version of the frame painter.
/// It only has an effect in the interactive REPL.
pub static FRAME_PAINTER: ExperimentalOption = ExperimentalOption::new(&FramePainter);

// No documentation needed here since this type isn't public.
// The static above provides all necessary details.
struct FramePainter;

impl ExperimentalOptionMarker for FramePainter {
    const IDENTIFIER: &'static str = "frame-painter";
    const DESCRIPTION: &'static str = "Draw the prompt with reedline's frame painter, which repaints only the cells that changed.";
    const STATUS: Status = Status::OptIn;
    const SINCE: Version = (0, 117, 1);
    // TODO: point this at the tracking issue once there is one.
    const ISSUE: u32 = 0;
}
