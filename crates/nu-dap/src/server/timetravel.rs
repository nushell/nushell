//! Backward navigation over the recorded tape: stepBack, reverseContinue,
//! and the shared `tt_goto` cursor move. None of these resume the eval
//! thread — they move the cursor and re-serve rebuilt history.
//!
//! Each handler responds before it moves the cursor: the spec has the
//! response come first, then the `stopped` event.

use super::{Session, THREAD_ID};
use crate::dap::types::{ContinueResponse, DapEvent};

impl Session {
    pub(super) fn on_step_back(&mut self, seq: i64, cmd: &str) {
        self.writer.respond(seq, cmd, ());
        let target = self.with_state(|session| {
            session
                .view_index
                .or_else(|| session.frontier())
                .map(|c| c.saturating_sub(1))
        });
        if let Some(Some(t)) = target {
            self.tt_goto(Some(t), "step");
        }
    }

    pub(super) fn on_reverse_continue(&mut self, seq: i64, cmd: &str) {
        self.writer.respond(
            seq,
            cmd,
            ContinueResponse {
                all_threads_continued: true,
            },
        );
        let target = self
            .with_state(|session| {
                let cur = session.view_index.or_else(|| session.frontier())?;
                let prev_bp = (0..cur).rev().find(|&j| {
                    session
                        .timeline
                        .get(j)
                        .map(|e| e.is_breakpoint)
                        .unwrap_or(false)
                });
                Some(prev_bp.unwrap_or(0))
            })
            .flatten();
        if let Some(t) = target {
            let reason = self
                .with_state(|i| i.timeline.get(t).map(|e| e.is_breakpoint).unwrap_or(false))
                .unwrap_or(false);
            self.tt_goto(Some(t), if reason { "breakpoint" } else { "step" });
        }
    }

    /// Move the time-travel cursor and emit `stopped`, after the stop's IR
    /// position as a live stop does. `target = Some(i)` views `timeline[i]`
    /// (rebuilds `history_snapshot`); `None` returns to the live frontier.
    /// Never resumes the eval thread.
    pub(super) fn tt_goto(&self, target: Option<usize>, reason: &'static str) {
        let Some(state) = &self.state else { return };
        let ir = {
            let mut session = state.session_state.lock();

            session.view_index = target;

            if let Some(i) = target {
                let entry = session.timeline.get(i).cloned();
                let baseline = session.baseline_env.clone();
                let nu = session.nu_constant.clone();
                let config = session.config.clone();
                let cache = state.cache.lock().clone();

                if let Some(entry) = entry {
                    session.history_snapshot = crate::variables::build_history_snapshot(
                        &entry,
                        baseline.as_ref(),
                        nu.as_ref(),
                        config,
                        cache,
                    );
                }
            }
            session.active_snapshot().ir.clone()
        };

        if let Some(ir) = ir {
            self.writer.event(ir.event());
        }
        self.writer.event(DapEvent::Stopped {
            reason,
            thread_id: THREAD_ID,
            all_threads_stopped: true,
            description: None,
            text: None,
        });
    }
}
