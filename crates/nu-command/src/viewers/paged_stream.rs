use nu_protocol::{ShellError, Signals, Span, Value, ValueIterator};
use std::{
    io,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::Duration,
};

use nu_utils::time::Instant;

/// How often to look for Ctrl+C while waiting for a row
const INTERRUPT_CHECK_INTERVAL: Duration = Duration::from_millis(100);

/// How long a stream has after Ctrl+C to end by itself. Most give an error value then.
const INTERRUPT_GRACE: Duration = Duration::from_millis(500);

/// Collects pages of a stream that may be slow, such as the output of `tail -f`.
///
/// Getting the next item can block for any time, so another thread does that. A page can then be
/// shown on time, even if it isn't full. The thread only runs the stream while a page is being
/// collected, so nothing is evaluated ahead of what is shown.
pub(super) struct PagedStream {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    rows: Vec<Value>,
    /// How many rows to collect. The thread waits once it has that many.
    wanted: usize,
    /// How long the page may take
    batch_duration: Duration,
    /// When the page is due. Once it has a row then, the thread doesn't start the next one, so the
    /// page is shown before anything else runs.
    ///
    /// Not set until the thread works on the page. A busy system can start or wake the thread late,
    /// and the page would then be due with its first row.
    deadline: Option<Instant>,
    /// The thread is waiting for the stream's next row
    getting_row: bool,
    /// The stream has ended
    ended: bool,
    /// Nobody wants more rows
    closed: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>, timeout: Duration) -> MutexGuard<'a, State> {
        let (state, _) = self
            .changed
            .wait_timeout(state, timeout)
            .unwrap_or_else(|e| e.into_inner());
        state
    }
}

impl PagedStream {
    pub fn spawn(stream: ValueIterator) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let thread_shared = shared.clone();
        thread::Builder::new()
            .name("table rows".into())
            // As much as the main thread usually has, for closures that recurse
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                // This also ends the pages if the stream panics.
                let _end = EndOnDrop(&thread_shared);
                collect_rows(stream, &thread_shared);
            })?;
        Ok(Self { shared })
    }

    /// The next rows, and whether the stream has ended. Waits for `size` rows, or for at least one
    /// if `batch_duration` has passed.
    pub fn next_page(
        &mut self,
        size: usize,
        batch_duration: Duration,
        signals: &Signals,
        span: Span,
    ) -> (Vec<Value>, bool) {
        let mut state = self.shared.lock();
        state.wanted = size;
        state.batch_duration = batch_duration;
        // The row the thread is already waiting for belongs to this page, so the time starts now.
        state.deadline = state.getting_row.then(|| Instant::now() + batch_duration);
        self.shared.changed.notify_all();

        while !state.ended && state.rows.len() < size {
            let left = state.deadline.map_or(INTERRUPT_CHECK_INTERVAL, |due| {
                due.saturating_duration_since(Instant::now())
            });
            // The page is due, and the thread waits until it is taken.
            if left.is_zero() && !state.rows.is_empty() {
                break;
            }
            if signals.interrupted() {
                return self.end_after_interrupt(state, span);
            }
            let timeout = if left.is_zero() {
                INTERRUPT_CHECK_INTERVAL
            } else {
                left.min(INTERRUPT_CHECK_INTERVAL)
            };
            state = self.shared.wait(state, timeout);
        }

        state.wanted = 0;
        (std::mem::take(&mut state.rows), state.ended)
    }

    fn end_after_interrupt(
        &self,
        mut state: MutexGuard<'_, State>,
        span: Span,
    ) -> (Vec<Value>, bool) {
        let rows_before = state.rows.len();
        let deadline = Instant::now() + INTERRUPT_GRACE;
        while !state.ended && state.rows.len() == rows_before {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                // The stream doesn't react, so don't wait for it. The thread stops once it gets
                // its next row.
                state
                    .rows
                    .push(Value::error(ShellError::Interrupted { span }, span));
                break;
            }
            state = self.shared.wait(state, left);
        }
        state.closed = true;
        (std::mem::take(&mut state.rows), true)
    }
}

impl Drop for PagedStream {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.changed.notify_all();
    }
}

fn collect_rows(mut stream: ValueIterator, shared: &Shared) {
    loop {
        let mut state = shared.lock();
        while state.rows.len() >= state.wanted
            || (!state.rows.is_empty() && state.deadline.is_some_and(|due| due <= Instant::now()))
        {
            if state.closed {
                return;
            }
            state = shared
                .changed
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
        if state.closed {
            return;
        }
        if state.deadline.is_none() {
            state.deadline = Some(Instant::now() + state.batch_duration);
            shared.changed.notify_all();
        }
        state.getting_row = true;
        drop(state);

        let Some(row) = stream.next() else { return };

        let is_error = row.is_error();
        let mut state = shared.lock();
        state.getting_row = false;
        state.rows.push(row);
        // Getting more rows could run more of a closure that has failed.
        if is_error {
            return;
        }
        // Wake the reader for the first row, which may be late, and for a full page.
        if state.rows.len() == 1 || state.rows.len() >= state.wanted {
            shared.changed.notify_all();
        }
    }
}

struct EndOnDrop<'a>(&'a Shared);

impl Drop for EndOnDrop<'_> {
    fn drop(&mut self) {
        self.0.lock().ended = true;
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };

    const SHORT: Duration = Duration::from_millis(50);
    const LONG: Duration = Duration::from_secs(60);

    fn rows(rows: impl IntoIterator<Item = i64>) -> Vec<Value> {
        rows.into_iter().map(Value::test_int).collect()
    }

    #[test]
    fn shows_rows_while_the_stream_is_waiting() -> io::Result<()> {
        let (send, receive) = mpsc::channel();
        let mut stream = PagedStream::spawn(Box::new(receive.into_iter()))?;
        for row in rows([1, 2]) {
            send.send(row).expect("the stream should be open");
        }

        // `send` is still open, so the stream has neither ended nor filled the page.
        let page = stream.next_page(1000, SHORT, &Signals::empty(), Span::test_data());
        assert_eq!(page, (rows([1, 2]), false));

        send.send(Value::test_int(3))
            .expect("the stream should be open");
        drop(send);
        let page = stream.next_page(1000, LONG, &Signals::empty(), Span::test_data());
        assert_eq!(page, (rows([3]), true));
        Ok(())
    }

    #[test]
    fn waits_for_the_first_row() -> io::Result<()> {
        let late = std::iter::once_with(|| {
            thread::sleep(SHORT * 4);
            Value::test_int(1)
        });
        let mut stream = PagedStream::spawn(Box::new(late))?;
        let (page, _) = stream.next_page(1000, SHORT, &Signals::empty(), Span::test_data());
        assert_eq!(page, rows([1]));
        Ok(())
    }

    #[test]
    fn time_of_a_page_starts_when_the_thread_works_on_it() {
        let shared = Arc::new(Shared::default());
        let mut stream = PagedStream {
            shared: shared.clone(),
        };
        // Without a thread, a page is only returned if the stream has ended.
        shared.lock().ended = true;
        let mut deadline_after_request = || {
            stream.next_page(1000, LONG, &Signals::empty(), Span::test_data());
            shared.lock().deadline
        };

        assert_eq!(deadline_after_request(), None);
        // A late row must not wait for the whole `batch_duration` once it has come.
        shared.lock().getting_row = true;
        assert!(deadline_after_request().is_some());

        shared.lock().getting_row = false;
        assert_eq!(deadline_after_request(), None);
        shared.lock().wanted = 1000;
        let thread_shared = shared.clone();
        let has_deadline =
            std::iter::once_with(move || Value::test_bool(thread_shared.lock().deadline.is_some()));
        collect_rows(Box::new(has_deadline), &shared);
        assert_eq!(shared.lock().rows, [Value::test_bool(true)]);
    }

    #[test]
    fn does_not_run_ahead_of_the_page() -> io::Result<()> {
        let started = Arc::new(AtomicUsize::new(0));
        let counter = started.clone();
        let endless = (1..).map(move |i| {
            counter.fetch_add(1, Ordering::SeqCst);
            Value::test_int(i)
        });
        let mut stream = PagedStream::spawn(Box::new(endless))?;

        thread::sleep(SHORT);
        assert_eq!(started.load(Ordering::SeqCst), 0);

        let page = stream.next_page(3, LONG, &Signals::empty(), Span::test_data());
        assert_eq!(page, (rows([1, 2, 3]), false));
        thread::sleep(SHORT);
        assert_eq!(started.load(Ordering::SeqCst), 3);
        Ok(())
    }

    #[test]
    fn does_not_start_a_row_once_the_page_is_due() -> io::Result<()> {
        let started = Arc::new(AtomicUsize::new(0));
        let counter = started.clone();
        let slow = (1..).map(move |i| {
            counter.fetch_add(1, Ordering::SeqCst);
            thread::sleep(SHORT * 2);
            Value::test_int(i)
        });
        let mut stream = PagedStream::spawn(Box::new(slow))?;
        let page = stream.next_page(1000, SHORT, &Signals::empty(), Span::test_data());
        assert_eq!(page, (rows([1]), false));
        thread::sleep(SHORT);
        assert_eq!(started.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[test]
    fn stops_waiting_when_interrupted() -> io::Result<()> {
        let (_send, receive) = mpsc::channel();
        let mut stream = PagedStream::spawn(Box::new(receive.into_iter()))?;
        let signals = Signals::new(Arc::new(AtomicBool::new(true)));
        let (page, ended) = stream.next_page(1000, LONG, &signals, Span::test_data());
        assert!(ended);
        assert!(
            matches!(&page[..], [Value::Error { error, .. }] if error.is_interrupt()),
            "{page:?}"
        );
        Ok(())
    }

    #[test]
    fn shows_a_due_page_at_once_after_an_interrupt() -> io::Result<()> {
        let interrupted = Arc::new(AtomicBool::new(false));
        let flag = interrupted.clone();
        let slow = (1..).map(move |i| {
            thread::sleep(SHORT * 2);
            flag.store(true, Ordering::SeqCst);
            Value::test_int(i)
        });
        let mut stream = PagedStream::spawn(Box::new(slow))?;
        let signals = Signals::new(interrupted);
        let page = stream.next_page(1000, SHORT, &signals, Span::test_data());
        assert_eq!(page, (rows([1]), false));
        Ok(())
    }

    #[test]
    fn leaves_the_reaction_to_an_interrupt_to_the_stream() -> io::Result<()> {
        let last_words = std::iter::once_with(|| {
            thread::sleep(SHORT * 3);
            Value::test_int(1)
        });
        let mut stream = PagedStream::spawn(Box::new(last_words))?;
        let signals = Signals::new(Arc::new(AtomicBool::new(true)));
        let page = stream.next_page(1000, LONG, &signals, Span::test_data());
        assert_eq!(page, (rows([1]), true));
        Ok(())
    }

    #[test]
    fn ends_if_the_stream_panics() -> io::Result<()> {
        let broken = rows([1])
            .into_iter()
            .chain(std::iter::once_with(|| panic!("expected in this test")));
        let mut stream = PagedStream::spawn(Box::new(broken))?;
        let page = stream.next_page(1000, LONG, &Signals::empty(), Span::test_data());
        assert_eq!(page, (rows([1]), true));
        Ok(())
    }
}
