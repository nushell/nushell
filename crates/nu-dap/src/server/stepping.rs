//! Forward execution control: continue, next/stepIn, stepOut, pause.
//! When scrubbing recorded history these navigate the tape; only at the live
//! frontier do they resume the eval thread.
//!
//! Each handler responds before it acts: once the eval thread runs, or the
//! cursor moves, a `stopped` event can follow at once, and the spec has the
//! response come first.

use super::Session;
use crate::dap::types::ContinueResponse;
use crate::state::RunMode;

impl Session {
    pub(super) fn on_continue(&mut self, seq: i64, cmd: &str) {
        self.writer.respond(
            seq,
            cmd,
            ContinueResponse {
                all_threads_continued: true,
            },
        );
        // In the past: forward to the next recorded breakpoint, else to the
        // frontier. Only at the frontier do we resume real execution.
        if let Some(Some(cur)) = self.with_state(|i| i.view_index) {
            let target = self
                .with_state(|session| {
                    let front = session.frontier().unwrap_or(cur);
                    (cur + 1..front).find(|&j| {
                        session
                            .timeline
                            .get(j)
                            .map(|e| e.is_breakpoint)
                            .unwrap_or(false)
                    })
                })
                .flatten();
            match target {
                Some(t) => self.tt_goto(Some(t), "breakpoint"),
                None => self.tt_goto(None, "step"), // back at the live frontier
            }
        } else {
            self.resume(RunMode::Continue);
        }
    }

    pub(super) fn on_next_or_step_in(&mut self, seq: i64, cmd: &str) {
        self.writer.respond(seq, cmd, ());
        if let Some(Some(cur)) = self.with_state(|i| i.view_index) {
            // Forward one line through recorded history.
            let front = self.with_state(|i| i.frontier()).flatten().unwrap_or(cur);
            if cur + 1 >= front {
                self.tt_goto(None, "step"); // reached the live frontier
            } else {
                self.tt_goto(Some(cur + 1), "step");
            }
        } else {
            let mode = if cmd == "next" {
                self.with_state(|session| RunMode::StepOver {
                    depth: session.paused_depth,
                    line: session.paused_line,
                })
            } else {
                self.with_state(|session| RunMode::StepIn {
                    depth: session.paused_depth,
                    line: session.paused_line,
                })
            }
            .unwrap_or(RunMode::Continue);
            self.resume(mode);
        }
    }

    pub(super) fn on_step_out(&mut self, seq: i64, cmd: &str) {
        self.writer.respond(seq, cmd, ());
        if let Some(Some(cur)) = self.with_state(|i| i.view_index) {
            let target = self.with_state(|session| {
                let front = session.frontier().unwrap_or(cur);
                let cur_depth = session.timeline.get(cur).map(|e| e.depth).unwrap_or(0);
                let j = (cur + 1..=front).find(|&j| {
                    session
                        .timeline
                        .get(j)
                        .map(|e| e.depth < cur_depth)
                        .unwrap_or(false)
                });
                (j, front)
            });
            match target {
                Some((Some(j), front)) if j < front => self.tt_goto(Some(j), "step"),
                _ => self.tt_goto(None, "step"),
            }
        } else {
            let mode = self
                .with_state(|session| RunMode::StepOut {
                    depth: session.paused_depth,
                })
                .unwrap_or(RunMode::Continue);
            self.resume(mode);
        }
    }

    pub(super) fn on_pause(&mut self, seq: i64, cmd: &str) {
        self.writer.respond(seq, cmd, ());
        if let Some(state) = &self.state {
            let mut session = state.session_state.lock();
            session.run_mode = RunMode::PauseRequested;
        }
    }
}
