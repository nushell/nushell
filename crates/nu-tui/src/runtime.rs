//! Interactive event loop (`tui run`) and headless render/replay (`tui debug`).
use crate::app::TuiApp;
use crate::hooks::call_closure;
use crate::image::{Images, kitty_delete};
use crate::render::{render, render_to_string};
use crate::session::Session;
use crate::stream::Readers;
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, MouseEventKind};
use crossterm::execute;
use crossterm::terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use nu_command::RawModeGuard;
use nu_protocol::{
    IntoPipelineData, PipelineData, ShellError, Span, Value,
    engine::{Closure, EngineState, Stack},
    shell_error::generic::GenericError,
};
use nu_utils::time::Instant;
use ratatui::backend::Backend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::{Terminal, backend::CrosstermBackend};
use std::fs::File;
use std::io::{self, IsTerminal, Stdout, Write, stdout};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

/// `tui run`s in progress. A run that starts while another is running was
/// started by one of that run's hooks (a `g` bind that asks for a row in a
/// `tui run --dialog`), so it leaves the terminal modes to the outer run.
static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// The last frame any `tui run` drew: what the terminal shows. A nested run
/// diffs its first frame against it and shows it behind a dialog, and the
/// outer run diffs against the nested run's last frame once it closes.
static SCREEN: Mutex<Option<Buffer>> = Mutex::new(None);

/// Frames drawn by every `tui run`, so a run can tell that another one drew
/// over its last frame.
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// Counts a run in [`RUNNING`] until dropped.
struct Running {
    nested: bool,
}

impl Running {
    fn enter() -> Self {
        Self {
            nested: RUNNING.fetch_add(1, Ordering::SeqCst) > 0,
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // The last run out leaves the alternate screen, and its frame with it.
        if RUNNING.fetch_sub(1, Ordering::SeqCst) == 1
            && let Ok(mut screen) = SCREEN.lock()
        {
            *screen = None;
        }
    }
}

/// The frame on screen, if a `tui run` drew it.
fn screen() -> Option<Buffer> {
    SCREEN.lock().ok().and_then(|screen| screen.clone())
}

/// Make `screen` (what the terminal shows) the frame `terminal` diffs its
/// next one against, so the next draw rewrites exactly the cells another
/// run changed. Without a screen of the same size, the terminal is cleared
/// and the next draw writes every cell. The cursor is hidden again: a
/// nested run's terminal shows it when dropped.
fn sync_with_screen<B: Backend>(terminal: &mut Terminal<B>, screen: Option<Buffer>) {
    let _ = terminal.hide_cursor();
    let area = terminal.current_buffer_mut().area;
    let base = match screen {
        Some(screen) if screen.area == area => screen,
        _ => {
            // `Backend::clear`, not `Terminal::clear`, which first asks the
            // terminal for the cursor position.
            let _ = terminal.backend_mut().clear();
            Buffer::empty(area)
        }
    };
    *terminal.current_buffer_mut() = base;
    // The base becomes the previous frame; the next draw starts on a blank
    // buffer.
    terminal.swap_buffers();
}

/// Draw one frame. When another run drew since `drawn` (this run's last
/// frame number, `None` before its first), diff against the screen instead
/// of this terminal's own last frame.
fn draw<B: Backend>(
    terminal: &mut Terminal<B>,
    session: &mut Session,
    drawn: &mut Option<u64>,
    span: Span,
) -> Result<(), ShellError> {
    if *drawn != Some(FRAMES.load(Ordering::SeqCst)) {
        sync_with_screen(terminal, screen());
    }
    let frame = terminal
        .draw(|frame| render(frame, session))
        .map_err(|e| io_error("failed to draw TUI", e.to_string(), span))?;
    if let Ok(mut screen) = SCREEN.lock() {
        *screen = Some(frame.buffer.clone());
    }
    *drawn = Some(FRAMES.fetch_add(1, Ordering::SeqCst) + 1);
    Ok(())
}

/// Options shared by `tui run` and `tui debug`.
pub struct RunOptions {
    /// Scripted events (`tui debug --keys`).
    pub keys: Vec<Event>,
    /// Stop replaying when this closure returns true (`tui debug --until`).
    pub until: Option<Closure>,
    /// Headless canvas size (`tui debug --size`).
    pub width: u16,
    pub height: u16,
    pub mouse: bool,
    pub dialog: bool,
    /// Popup size (`tui run --dialog --size`). `None` picks 3/4 of the screen.
    pub popup_width: Option<u16>,
    pub popup_height: Option<u16>,
    pub refresh: Option<Duration>,
    pub using: Option<Closure>,
    pub span: Span,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            until: None,
            width: 80,
            height: 24,
            mouse: true,
            dialog: false,
            popup_width: None,
            popup_height: None,
            refresh: None,
            using: None,
            span: Span::unknown(),
        }
    }
}

/// Build `app`'s session and check it. Its streams are not read yet: the
/// caller opens [`Readers`] once nothing else can fail first, so an early
/// error leaves a saved `tui` value's stream unread.
fn prepare_session(
    app: TuiApp,
    engine_state: &EngineState,
    stack: &Stack,
    cwd: PathBuf,
) -> Result<Session, ShellError> {
    crate::theme::check_config(&stack.get_config(engine_state).tui)?;
    let session = Session::with_engine(app, cwd, Some((engine_state.clone(), stack.clone())));
    check_sources(&session)?;
    check_binds(&session)?;
    Ok(session)
}

/// A `tui bind --when <id>` naming no widget would never fire, with no
/// hint why.
fn check_binds(session: &Session) -> Result<(), ShellError> {
    let Some(id) = session
        .app
        .binds
        .iter()
        .filter_map(|b| b.when.as_deref())
        .find(|id| session.widget(id).is_none())
    else {
        return Ok(());
    };
    let ids: Vec<&str> = session.app.iter().map(|w| w.id.as_str()).collect();
    Err(ShellError::Generic(GenericError::new_internal(
        "unknown --when id",
        format!(
            "a `tui bind --when` names '{id}', but no widget has that id. Widgets: {}",
            ids.join(", ")
        ),
    )))
}

/// The graphics protocol previews draw images with, per
/// `$env.config.tui.image_protocol`: `none` disables images, `auto` (the
/// default) asks the terminal, and a protocol name forces it. Nothing is
/// asked when no widget can show an image, so other TUIs start as before.
/// Headless runs never ask and never force: half blocks are the only
/// protocol that is plain text on a test canvas.
fn images_for(
    engine_state: &EngineState,
    stack: &Stack,
    session: &Session,
    query: bool,
) -> Option<Images> {
    use ratatui_image::picker::cap_parser::QueryStdioOptions;
    use ratatui_image::picker::{Picker, ProtocolType};
    let shows_images = session
        .app
        .iter()
        .any(|w| matches!(w.kind, crate::widget::WidgetKind::Preview(_)));
    if !shows_images {
        return None;
    }
    let config = stack.get_config(engine_state);
    let setting = config
        .tui
        .get("image_protocol")
        .and_then(|value| value.as_str().ok())
        .unwrap_or("auto")
        .to_string();
    let forced = match setting.as_str() {
        "none" => return None,
        // Half blocks need no cell size, so the terminal is not asked.
        "halfblocks" => return Some(Images::headless()),
        "kitty" => Some(ProtocolType::Kitty),
        "sixel" => Some(ProtocolType::Sixel),
        "iterm2" => Some(ProtocolType::Iterm2),
        _ => None,
    };
    if !query {
        return Some(Images::headless());
    }
    // The query writes to the terminal and reads its answers from stdin,
    // so it must run before any event is read. A terminal that answers
    // nothing gets half blocks at the default cell size. With stdout piped
    // it talks to `/dev/tty` instead, as the TUI then draws there.
    // Also probe for shared memory transmission (local terminals read the
    // pixels straight from a POSIX shm object: no chunked stream, no blank
    // frame on replace) and zlib compression for the base64 fallback.
    let options = QueryStdioOptions {
        kitty_compression: true,
        #[cfg(not(windows))]
        kitty_shared_memory_object: QueryStdioOptions::probe_kitty_smo(),
        #[cfg(not(windows))]
        stdio: query_stdio(),
        ..QueryStdioOptions::default()
    };
    // On Windows the query is written to stdout whatever `stdio` says, so
    // with stdout piped it would land in the pipeline's input: do not ask.
    let piped = cfg!(windows) && !stdout().is_terminal();
    let images = match (!piped).then(|| Picker::from_query_stdio_with_options(options)) {
        Some(Ok(picker)) => Images::new(picker),
        _ => Images::headless(),
    };
    Some(match forced {
        Some(protocol) => images.with_protocol(protocol),
        None => images,
    })
}

/// Where the TUI draws: stdout while that is the terminal, else the
/// terminal itself (`/dev/tty`), so that `nu browse.nu | get name` gets
/// only what `tui run` returns and the screen still shows. Keys come from
/// the terminal either way: crossterm reads `/dev/tty` when stdin is not one.
/// With no terminal at all (a test, a cron job) it is stdout as before.
pub(crate) enum Tty {
    Stdout(Stdout),
    Device(File),
}

impl Tty {
    pub(crate) fn open() -> Self {
        let out = stdout();
        if out.is_terminal() {
            return Self::Stdout(out);
        }
        let device = if cfg!(windows) { "CONOUT$" } else { "/dev/tty" };
        File::options()
            .read(true)
            .write(true)
            .open(device)
            .map_or(Self::Stdout(out), Self::Device)
    }
}

impl Tty {
    /// Whether the TUI's output reaches a terminal at all.
    pub(crate) fn is_terminal(&self) -> bool {
        match self {
            Self::Stdout(out) => out.is_terminal(),
            Self::Device(_) => true,
        }
    }
}

impl Write for Tty {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Stdout(out) => out.write(buf),
            Self::Device(file) => file.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Stdout(out) => out.flush(),
            Self::Device(file) => file.flush(),
        }
    }
}

/// The descriptors the image query uses when stdout is not the terminal:
/// `None` keeps stdio. The query goes to `/dev/tty`; its answers are read
/// from stdin while that is the terminal, since macOS's `poll` reports
/// `/dev/tty` invalid, which would end the query before the terminal
/// answers and leave its replies for the key reader to trip over.
#[cfg(not(windows))]
fn query_stdio() -> Option<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    use std::os::fd::{AsFd, OwnedFd};
    if stdout().is_terminal() {
        return None;
    }
    let tty = File::options()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    let input = if io::stdin().is_terminal() {
        io::stdin().as_fd().try_clone_to_owned()
    } else {
        tty.as_fd().try_clone_to_owned()
    };
    Some((input.ok()?, OwnedFd::from(tty)))
}

/// Free the Kitty images this run transmitted. Sent while the terminal is
/// still ours, before the alternate screen closes.
fn free_kitty_images(session: &Session, out: &mut impl Write) {
    let ids = session.kitty_ids_to_free();
    if ids.is_empty() {
        return;
    }
    let tmux = session.images.as_ref().is_some_and(Images::is_tmux);
    let _ = out.write_all(kitty_delete(&ids, tmux).as_bytes());
    let _ = out.flush();
}

/// A widget with `--from` or a source closure that has no table, tree, or
/// select to follow would stay empty with no hint why, so it is an error
/// pointing at its builder. [`Session::sources`] decides what each widget
/// follows; whether it finds one does not depend on focus or the page, so
/// the starting state is enough to check. A preview without `--from` is not
/// checked: it says "(nothing to preview)".
fn check_sources(session: &Session) -> Result<(), ShellError> {
    let sources = session.sources();
    let Some((id, source)) = session.app.iter().find_map(|w| {
        let source = w.source.as_ref()?;
        (!sources.contains_key(&w.id)).then_some((&w.id, source))
    }) else {
        return Ok(());
    };
    let row_sources = || {
        let ids: Vec<&str> = session
            .app
            .iter()
            .filter(|w| w.kind.is_row_source() && w.id != *id)
            .map(|w| w.id.as_str())
            .collect();
        if ids.is_empty() {
            "none".to_string()
        } else {
            ids.join(", ")
        }
    };
    let (title, detail) = match source.from.as_deref() {
        None => (
            "nothing for the closure to follow",
            format!(
                "`{id}` runs its closure on the highlighted row of a table, tree, or select, but none can be followed: a widget never follows its own row, or one that follows it. Add one, or drop the closure"
            ),
        ),
        Some(from) => match session.kind(from) {
            None => (
                "unknown --from id",
                format!(
                    "`{id}` follows '{from}', but no widget has that id. Tables, trees, and selects: {}",
                    row_sources()
                ),
            ),
            Some(kind) if !kind.is_row_source() => (
                "--from must name a table, tree, or select",
                format!(
                    "`{id}` follows '{from}', which is a {}. Tables, trees, and selects: {}",
                    kind.type_name(),
                    row_sources()
                ),
            ),
            Some(_) if from == id => (
                "a widget cannot follow itself",
                format!(
                    "`{id}` names its own id in --from. Name another table, tree, or select: {}",
                    row_sources()
                ),
            ),
            Some(_) => (
                "--from ids form a loop",
                format!(
                    "`{id}` follows '{from}', which follows `{id}` in turn, so none of them has a row to show"
                ),
            ),
        },
    };
    Err(ShellError::Generic(GenericError::new(
        title,
        detail,
        source.span,
    )))
}

/// Render without a TTY. Replays `--keys` if given, then returns the result
/// record with the painted `screen` and the resolved widget tree.
pub fn debug(
    app: TuiApp,
    engine_state: &EngineState,
    stack: &Stack,
    opts: RunOptions,
    cwd: PathBuf,
) -> Result<PipelineData, ShellError> {
    let mut session = prepare_session(app, engine_state, stack, cwd)?;
    if let Some(images) = images_for(engine_state, stack, &session, false) {
        session.enable_images(images);
    }
    let frame = Rect {
        x: 0,
        y: 0,
        width: opts.width,
        height: opts.height,
    };
    if opts.dialog {
        session.enable_dialog(frame, opts.popup_width, opts.popup_height);
    }
    // Lay out before anything runs a closure, so each runs once at its
    // pane size rather than once at the terminal size and again after.
    session.layout(session.dialog_content_area(frame));
    // Streams are read until they end, for at most five seconds. Each
    // keeps its newest rows, as in `tui run`. They share one channel, so a
    // child's `ls` is read alongside an endless outer stream.
    let mut readers = Readers::open(&session.app, engine_state);
    let deadline = Instant::now() + Duration::from_secs(5);
    while readers.is_live() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        readers.poll(left, |owners, values| session.append_values(owners, values));
    }
    session.stream_live = readers.is_live();
    if let Some(closure) = opts.using.clone() {
        session.run_hook(closure);
    }
    // As `tui run` does after its first frame, and below after each key.
    while let Some(suspend) = session.suspend.take() {
        session.run_suspended(suspend);
    }
    session.poll_images(true);
    for event in &opts.keys {
        session.handle_event(event);
        // A suspended hook may queue another; run them all before the next key.
        while let Some(suspend) = session.suspend.take() {
            session.run_suspended(suspend);
        }
        session.layout(session.dialog_content_area(frame));
        session.poll_images(true);
        if session.outcome.is_some() {
            break;
        }
        if let Some(until) = &opts.until
            && until_holds(&session, engine_state, stack, until.clone(), opts.span)?
        {
            break;
        }
    }
    let screen = render_to_string(&mut session, opts.width, opts.height)
        .map_err(|e| io_error("failed to render headless TUI", e, opts.span))?;
    // Stop what is still producing before the caller moves on.
    drop(readers);
    let mut rec = session.result_fields(opts.span, Some(screen));
    for (k, v) in session.debug_record(opts.span) {
        rec.insert(k, v);
    }
    Ok(Value::record(rec, opts.span).into_pipeline_data())
}

fn until_holds(
    session: &Session,
    engine_state: &EngineState,
    stack: &Stack,
    closure: Closure,
    span: Span,
) -> Result<bool, ShellError> {
    let state = session.state_record(span);
    let value = call_closure(engine_state, stack, closure, state)?.into_value(span)?;
    value.as_bool()
}

/// Own the terminal until the user submits or quits. A run started by a
/// hook of another run draws over it, in the terminal modes the outer run
/// set (alternate screen, raw mode, mouse capture), and a dialog shows the
/// outer TUI dimmed behind it.
pub fn run(
    app: TuiApp,
    engine_state: &EngineState,
    stack: &Stack,
    opts: RunOptions,
    cwd: PathBuf,
) -> Result<PipelineData, ShellError> {
    let running = Running::enter();
    let mut session = prepare_session(app, engine_state, stack, cwd)?;
    // Raw mode is already on under a nested run; its guard would switch it
    // off and on again when the run ends.
    stack.require_stdin(opts.span)?;
    let mut raw = if running.nested {
        None
    } else {
        Some(RawModeGuard::enter(opts.span)?)
    };
    if let Some(images) = images_for(engine_state, stack, &session, true) {
        session.enable_images(images);
    }
    let (term_w, term_h) = crossterm::terminal::size()
        .map_err(|e| io_error("failed to read terminal size", e.to_string(), opts.span))?;
    if opts.dialog {
        session.enable_dialog(
            Rect {
                x: 0,
                y: 0,
                width: term_w,
                height: term_h,
            },
            opts.popup_width,
            opts.popup_height,
        );
    }
    let mut guard = if running.nested {
        session.underlay = screen();
        None
    } else {
        Some(TerminalGuard::enter(opts.mouse, true, opts.span)?)
    };
    let backend = CrosstermBackend::new(Tty::open());
    let mut terminal = Terminal::new(backend)
        .map_err(|e| io_error("failed to create terminal", e.to_string(), opts.span))?;
    // Lay out once before the first frame so closures see their pane size.
    let screen = Rect {
        x: 0,
        y: 0,
        width: term_w,
        height: term_h,
    };
    session.layout(session.dialog_content_area(screen));
    // A top-level run starts on the blank screen it just cleared, which is
    // what a new terminal diffs against; a nested run starts on the outer's.
    // Set before the first hook, which may run a TUI of its own.
    let mut drawn = (!running.nested).then(|| FRAMES.load(Ordering::SeqCst));
    // Dropped on every return, which stops the streams still producing.
    let mut readers = Readers::open(&session.app, engine_state);
    session.stream_live = readers.is_live();

    // The hook runs once before the first frame; with --refresh it then
    // repeats on the interval. Data it returns replaces the piped data for
    // good (see `Session::replace_data`), however far a stream has got.
    if let Some(closure) = opts.using.clone() {
        session.run_hook(closure);
    }
    let mut last_refresh = Instant::now();

    loop {
        readers.poll(Duration::ZERO, |owners, values| {
            session.append_values(owners, values)
        });
        session.stream_live = readers.is_live();
        session.poll_images(false);

        if let (Some(interval), Some(closure)) = (opts.refresh, opts.using.clone())
            && last_refresh.elapsed() >= interval
        {
            last_refresh = Instant::now();
            session.run_hook(closure);
        }

        // A nested run a hook opened read the resize events while it was
        // up, so a dialog here still has the old screen: give it the size.
        if drawn != Some(FRAMES.load(Ordering::SeqCst))
            && let Ok((w, h)) = crossterm::terminal::size()
        {
            session.handle_event(&Event::Resize(w, h));
        }

        draw(&mut terminal, &mut session, &mut drawn, opts.span)?;

        let poll = if session.is_resizing() {
            Duration::from_millis(8)
        } else if opts.refresh.is_some() {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(50)
        };

        if wait_for_event(&mut session, poll, opts.span)? {
            for event in drain_events(opts.span)? {
                if let Event::Resize(_, _) = event {
                    let _ = terminal.autoresize();
                }
                session.handle_event(&event);
                // A suspended hook runs before the next key, and a second
                // one in this batch would replace it. The keys left in the
                // batch were read before it ran, so its program never sees
                // them: drop them, as for a nested run below.
                if session.outcome.is_some() || session.suspend.is_some() {
                    break;
                }
                // A hook ran a nested TUI. Keys typed after this one were
                // meant for it (`g17` then Enter), but those already in this
                // batch were read before it opened, so it never saw them.
                // Drop them: handled here, Enter would submit this TUI.
                if drawn != Some(FRAMES.load(Ordering::SeqCst)) {
                    break;
                }
            }
        }

        if session.outcome.is_some() {
            break;
        }

        if let Some(suspend) = session.suspend.take() {
            // The terminal modes are the outer run's under a nested one, so
            // this run has none to give up.
            let (Some(held_raw), Some(held_guard)) = (raw.take(), guard.take()) else {
                session.error = Some("a TUI that a hook opened cannot suspend".into());
                continue;
            };
            // The hook gets the terminal: raw mode and the mouse off, the
            // cursor at its area if it has one, else the normal screen back.
            // Pictures are freed first and sent again when everything is
            // drawn afresh afterwards.
            free_kitty_images(&session, terminal.backend_mut());
            let keep_screen = suspend.area.is_some();
            held_guard.suspend(keep_screen);
            drop(held_raw);
            if let Some(area) = suspend.area {
                let _ = execute!(terminal.backend_mut(), MoveTo(area.x, area.y));
            }
            session.run_suspended(suspend);
            raw = Some(RawModeGuard::enter(opts.span)?);
            guard = Some(TerminalGuard::enter(opts.mouse, true, opts.span)?);
            session.reset_images();
            // `Terminal::clear` would first ask where the cursor is, a query
            // crossterm sends to stdout, which may be a pipe. A resize to the
            // current size clears and forces the full redraw without asking.
            terminal
                .size()
                .and_then(|size| terminal.resize(size.into()))
                .map_err(|e| io_error("failed to clear the screen", e.to_string(), opts.span))?;
        }
    }

    // Stop the streams while the alternate screen still hides anything a
    // stopping producer prints.
    drop(readers);
    free_kitty_images(&session, terminal.backend_mut());
    drop(terminal);
    Ok(Value::record(session.result_fields(opts.span, None), opts.span).into_pipeline_data())
}

/// Sleep until a terminal event arrives (true), or until `timeout` passes
/// or a preview job delivers (false), so its result is drawn when it is
/// ready and not at the next tick. Nothing here wakes the event poll, so a
/// running job cuts the sleep into slices of [`Session::image_wait`].
fn wait_for_event(
    session: &mut Session,
    timeout: Duration,
    span: Span,
) -> Result<bool, ShellError> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let slice = session.image_wait().map_or(left, |wait| wait.min(left));
        if event::poll(slice)
            .map_err(|e| io_error("failed to poll terminal events", e.to_string(), span))?
        {
            return Ok(true);
        }
        if session.poll_images(false) || slice == left {
            return Ok(false);
        }
    }
}

/// Read every pending event. A run of drag events collapses to its last
/// position (only the final one matters), in place, so a `Down, Drag, Up`
/// sequence keeps its order.
fn drain_events(span: Span) -> Result<Vec<Event>, ShellError> {
    let mut events: Vec<Event> = Vec::new();
    loop {
        let event = event::read()
            .map_err(|e| io_error("failed to read terminal event", e.to_string(), span))?;
        let is_drag =
            |e: &Event| matches!(e, Event::Mouse(m) if matches!(m.kind, MouseEventKind::Drag(_)));
        match events.last_mut() {
            Some(last) if is_drag(last) && is_drag(&event) => *last = event,
            _ => events.push(event),
        }
        let more = event::poll(Duration::ZERO)
            .map_err(|e| io_error("failed to poll terminal events", e.to_string(), span))?;
        if !more {
            break;
        }
    }
    Ok(events)
}

fn io_error(title: impl Into<String>, msg: impl Into<String>, span: Span) -> ShellError {
    ShellError::Generic(GenericError::new(title.into(), msg.into(), span))
}

struct TerminalGuard {
    out: Tty,
    mouse: bool,
    alt_screen: bool,
}

impl TerminalGuard {
    fn enter(mouse: bool, alt_screen: bool, span: Span) -> Result<Self, ShellError> {
        let mut out = Tty::open();
        if alt_screen {
            // Blank, not whatever the alternate screen held: ratatui never
            // writes a cell that matches its blank first buffer, and a cell
            // over the terminal-colored surface does. (`Terminal::clear`
            // would also query the cursor, which some terminals never answer.)
            execute!(out, EnterAlternateScreen, Clear(ClearType::All))
                .map_err(|e| io_error("failed to enter alternate screen", e.to_string(), span))?;
        }
        if mouse && let Err(e) = execute!(out, EnableMouseCapture) {
            if alt_screen {
                let _ = execute!(out, LeaveAlternateScreen);
            }
            return Err(io_error(
                "failed to enable mouse capture",
                e.to_string(),
                span,
            ));
        }
        // Last, so nothing above can fail with the cursor hidden.
        let _ = execute!(out, Hide);
        Ok(Self {
            out,
            mouse,
            alt_screen,
        })
    }

    /// Give the terminal up for a while. With `keep_screen` the alternate
    /// screen stays, so what the TUI drew remains round whatever runs next.
    /// Coming back is a plain [`TerminalGuard::enter`] either way: entering
    /// the alternate screen while on it saves the cursor and clears it
    /// (xterm, Ghostty), and the TUI redraws in full anyway, while a program
    /// that used the alternate screen itself has left it.
    fn suspend(mut self, keep_screen: bool) {
        self.alt_screen &= !keep_screen;
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let out = &mut self.out;
        if self.mouse {
            let _ = execute!(out, DisableMouseCapture);
        }
        if self.alt_screen {
            let _ = execute!(out, LeaveAlternateScreen);
        }
        let _ = execute!(out, Show);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::style::Style;
    use ratatui::widgets::Paragraph;

    fn draw_text(terminal: &mut Terminal<TestBackend>, text: &str) {
        terminal
            .draw(|f| f.render_widget(Paragraph::new(text), f.area()))
            .expect("draw");
    }

    /// What the terminal shows on its first line.
    fn first_line(terminal: &Terminal<TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        (0..buffer.area.width)
            .filter_map(|x| buffer.cell((x, 0)))
            .map(|c| c.symbol())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    /// Write `text` straight to the terminal, as a nested run's terminal
    /// would, and return that run's frame.
    fn draw_over(terminal: &mut Terminal<TestBackend>, text: &str) -> Buffer {
        let mut frame = Buffer::empty(terminal.backend().buffer().area);
        frame.set_string(0, 0, text, Style::default());
        let cells: Vec<_> = frame
            .content
            .iter()
            .enumerate()
            .map(|(i, cell)| {
                let (x, y) = frame.pos_of(i);
                (x, y, cell)
            })
            .collect();
        terminal
            .backend_mut()
            .draw(cells.into_iter())
            .expect("draw");
        frame
    }

    #[test]
    fn a_run_redraws_what_a_nested_run_drew_over() {
        let mut terminal = Terminal::new(TestBackend::new(20, 2)).expect("terminal");
        draw_text(&mut terminal, "outer");
        let nested = draw_over(&mut terminal, "dialog");
        // Diffed against its own last frame, the same frame writes nothing.
        draw_text(&mut terminal, "outer");
        assert_eq!(first_line(&terminal), "dialog");

        sync_with_screen(&mut terminal, Some(nested));
        draw_text(&mut terminal, "outer");
        assert_eq!(first_line(&terminal), "outer");
    }

    #[test]
    fn a_run_with_no_screen_to_diff_against_redraws_every_cell() {
        let mut terminal = Terminal::new(TestBackend::new(20, 2)).expect("terminal");
        draw_text(&mut terminal, "outer");
        draw_over(&mut terminal, "dialog");
        // A frame of another size can't be the screen, so it counts as none.
        let other_size = Buffer::empty(Rect::new(0, 0, 10, 2));
        sync_with_screen(&mut terminal, Some(other_size));
        draw_text(&mut terminal, "outer");
        assert_eq!(first_line(&terminal), "outer");
    }
}
