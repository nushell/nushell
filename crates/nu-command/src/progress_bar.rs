use indicatif::{ProgressBar, ProgressDrawTarget, ProgressState, ProgressStyle, TermLike};
use nu_protocol::{
    PipelineData, Value,
    engine::{EngineState, StatusLine, StatusLineGuard},
};
use std::{
    borrow::Cow,
    fmt,
    io::{self, IsTerminal, Write},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

// This module includes the progress bar used to show the progress when using the command `save`
// Eventually it would be nice to find a better place for it.

pub struct NuProgressBar {
    pub pb: ProgressBar,
}

impl NuProgressBar {
    pub fn new(total_bytes: Option<u64>) -> NuProgressBar {
        // Let's create the progress bar template.
        let template = match total_bytes {
            Some(_) => {
                // We will use a progress bar if we know the total bytes of the stream
                ProgressStyle::with_template(
                    "{spinner:.green} [{elapsed_precise}] [{bar:30.cyan/blue}] [{bytes}/{total_bytes}] {binary_bytes_per_sec} ({eta}) {wide_msg}",
                )
            }
            _ => {
                // But if we don't know the total then we just show the stats progress
                ProgressStyle::with_template(
                    "{spinner:.green} [{elapsed_precise}] {bytes} {binary_bytes_per_sec} {wide_msg}",
                )
            }
        };

        let total_bytes = total_bytes.unwrap_or_default();

        let new_progress_bar = ProgressBar::new(total_bytes);
        new_progress_bar.set_style(
            template
                .unwrap_or_else(|_| ProgressStyle::default_bar())
                .with_key("eta", |state: &ProgressState, w: &mut dyn fmt::Write| {
                    let _ = fmt::write(w, format_args!("{:.1}s", state.eta().as_secs_f64()));
                })
                .progress_chars("#>-"),
        );

        NuProgressBar {
            pb: new_progress_bar,
        }
    }

    pub fn update_bar(&mut self, bytes_processed: u64) {
        self.pb.set_position(bytes_processed);
    }

    pub fn abandoned_msg(&self, msg: impl Into<Cow<'static, str>>) {
        self.pb.abandon_with_message(msg);
    }
}

/// The progress of a loop over items. The bar is on stderr, and only if that is a terminal.
/// What nushell prints meanwhile goes above it.
pub struct ItemProgress {
    bar: ProgressBar,
    guard: Mutex<Option<StatusLineGuard>>,
}

/// Draws a bar on stderr, unless it is hidden. The bar is always on one line: what doesn't fit is
/// cut off, so that no line above it gets cleared.
#[derive(Debug, Default, Clone)]
struct BarTerminal(Arc<Mutex<BarTerminalState>>);

#[derive(Debug, Default)]
struct BarTerminalState {
    is_hidden: bool,
    is_drawn: bool,
    /// What the bar wrote since it was last flushed
    pending: String,
}

const CLEAR_LINE: &str = "\r\x1b[2K";

impl BarTerminal {
    fn lock(&self) -> MutexGuard<'_, BarTerminalState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self, text: &str) -> io::Result<()> {
        self.lock().pending.push_str(text);
        Ok(())
    }
}

impl StatusLine for BarTerminal {
    fn hide(&self) {
        let mut state = self.lock();
        state.is_hidden = true;
        state.pending.clear();
        if std::mem::take(&mut state.is_drawn) {
            let _ = io::stderr().write_all(CLEAR_LINE.as_bytes());
        }
    }

    fn show(&self) {
        self.lock().is_hidden = false;
    }
}

impl TermLike for BarTerminal {
    fn width(&self) -> u16 {
        nu_utils::terminal_size().map_or(80, |(columns, _)| columns.min(80))
    }

    fn move_cursor_up(&self, _n: usize) -> io::Result<()> {
        Ok(())
    }

    fn move_cursor_down(&self, _n: usize) -> io::Result<()> {
        Ok(())
    }

    fn move_cursor_right(&self, n: usize) -> io::Result<()> {
        self.move_cursor(n, 'C')
    }

    fn move_cursor_left(&self, n: usize) -> io::Result<()> {
        self.move_cursor(n, 'D')
    }

    fn write_line(&self, s: &str) -> io::Result<()> {
        self.write(s)
    }

    fn write_str(&self, s: &str) -> io::Result<()> {
        self.write(s)
    }

    fn clear_line(&self) -> io::Result<()> {
        self.write(CLEAR_LINE)
    }

    fn flush(&self) -> io::Result<()> {
        let mut state = self.lock();
        let pending = std::mem::take(&mut state.pending);
        if state.is_hidden || pending.is_empty() {
            return Ok(());
        }
        state.is_drawn = true;
        // Without automatic line breaks
        io::stderr().write_all(format!("\x1b[?7l{pending}\x1b[?7h").as_bytes())
    }
}

impl BarTerminal {
    fn move_cursor(&self, n: usize, direction: char) -> io::Result<()> {
        if n > 0 {
            self.write(&format!("\x1b[{n}{direction}"))?;
        }
        Ok(())
    }
}

impl ItemProgress {
    /// Show a bar for the items of `input`. It has no end if their number isn't known yet.
    pub fn new(engine_state: &EngineState, input: &PipelineData) -> Self {
        let total = match input {
            PipelineData::Value(Value::List { vals, .. }, ..) => Some(vals.len() as u64),
            PipelineData::Value(Value::Range { val, .. }, ..) if val.is_bounded() => {
                val.item_count().and_then(|count| count.try_into().ok())
            }
            _ => None,
        };
        // A background job would draw over the prompt, and a loop inside another one over its bar.
        let terminal = BarTerminal::default();
        let guard = if !io::stderr().is_terminal()
            || total == Some(0)
            || engine_state.is_background_job()
        {
            None
        } else {
            let line = Arc::new(terminal.clone());
            engine_state.job_output.show_status_line(line)
        };
        let target = match guard {
            Some(_) => ProgressDrawTarget::term_like(Box::new(terminal)),
            None => ProgressDrawTarget::hidden(),
        };
        let bar = ProgressBar::with_draw_target(total, target);
        let template = match total {
            Some(_) => {
                "{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {pos}/{len} ({eta})"
            }
            None => "{spinner:.green} [{elapsed_precise}] {pos}",
        };
        bar.set_style(
            ProgressStyle::with_template(template)
                .unwrap_or_else(|_| ProgressStyle::default_bar())
                .progress_chars("#>-"),
        );

        if guard.is_some() {
            bar.enable_steady_tick(Duration::from_millis(100));
        }
        Self {
            bar,
            guard: Mutex::new(guard),
        }
    }

    /// Count one more item as done.
    pub fn item_done(&self) {
        self.bar.inc(1);
    }

    /// Take the bar off the terminal.
    pub fn finish(&self) {
        self.bar.finish_and_clear();
        self.guard
            .lock()
            .unwrap_or_else(|poisoned_error| poisoned_error.into_inner())
            .take();
    }
}

impl Drop for ItemProgress {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Counts an item as done when the next one is asked for, for a loop that is finished with one
/// item before it gets the next.
pub struct ProgressIter<I> {
    iter: I,
    progress: Option<ItemProgress>,
    started: bool,
}

impl<I> ProgressIter<I> {
    pub fn new(iter: I, progress: Option<ItemProgress>) -> Self {
        Self {
            iter,
            progress,
            started: false,
        }
    }
}

impl<I: Iterator> Iterator for ProgressIter<I> {
    type Item = I::Item;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(progress) = &self.progress
            && self.started
        {
            progress.item_done();
        }
        let item = self.iter.next();
        self.started = item.is_some();
        if item.is_none() {
            self.progress = None;
        }
        item
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_an_item_once_the_next_one_is_needed() {
        let bar = ProgressBar::hidden();
        let progress = ItemProgress {
            bar: bar.clone(),
            guard: Mutex::new(None),
        };
        let mut iter = ProgressIter::new([1, 2].into_iter(), Some(progress));
        for (item, done) in [(Some(1), 0), (Some(2), 1), (None, 2), (None, 2)] {
            assert_eq!(iter.next(), item);
            assert_eq!(bar.position(), done);
        }
        assert!(bar.is_finished());
    }
}
