use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode},
};
use nu_protocol::{ShellError, Signals, Span, shell_error::generic::GenericError};
use std::{
    error::Error,
    fmt,
    io::{self, Write},
    path::Path,
    time::Duration,
};

/// The outcome of one key press while a confirmation prompt is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyOutcome {
    Continue,
    Backspace,
    Yes,
    No,
    Interrupted,
}

/// The answer to a confirmation prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptOutcome {
    Yes,
    No,
    Interrupted,
}

/// An error returned while asking the user to confirm an action.
#[derive(Debug)]
pub enum InteractionError {
    /// The prompt was interrupted with Ctrl+C or by the command's [`Signals`].
    Interrupted,
    /// The prompt could not be shown or read.
    Io(io::Error),
}

impl fmt::Display for InteractionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interrupted => f.write_str("interrupted"),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl Error for InteractionError {}

impl From<io::Error> for InteractionError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Returns whether `path` names an existing directory entry, including a
/// symlink whose target does not exist.
pub fn entry_exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Returns whether `path` is an existing directory, without following symlinks.
pub fn is_directory(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
}

/// Returns whether `source` and `dest` refer to the same file.
pub fn is_same_file(source: &Path, dest: &Path) -> bool {
    if source == dest {
        return true;
    }
    if let (Ok(source), Ok(dest)) = (source.canonicalize(), dest.canonicalize())
        && source == dest
    {
        return true;
    }
    same_file_metadata(source, dest)
}

#[cfg(unix)]
fn same_file_metadata(source: &Path, dest: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    match (source.metadata(), dest.metadata()) {
        (Ok(source), Ok(dest)) => source.dev() == dest.dev() && source.ino() == dest.ino(),
        _ => false,
    }
}

#[cfg(windows)]
fn same_file_metadata(source: &Path, dest: &Path) -> bool {
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    fn file_identity(path: &Path) -> Option<(u32, u32, u32)> {
        let file = File::open(path).ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `file` owns a valid handle for the duration of this call.
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
        Some((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    }

    match (file_identity(source), file_identity(dest)) {
        (Some(source), Some(dest)) => source == dest,
        _ => false,
    }
}

#[cfg(not(any(unix, windows)))]
fn same_file_metadata(_source: &Path, _dest: &Path) -> bool {
    false
}

/// Asks the user to confirm `prompt` when `interactive` is true.
///
/// Returns `Ok(None)` when not interactive, `Ok(Some(true))` when the user
/// confirmed and `Ok(Some(false))` when the user declined. An interrupt from
/// `signals` or Ctrl+C aborts the prompt with [`InteractionError::Interrupted`].
pub fn try_interaction(
    interactive: bool,
    prompt: impl Into<String>,
    signals: &Signals,
) -> Result<Option<bool>, InteractionError> {
    if !interactive {
        return Ok(None);
    }
    if signals.interrupted() {
        return Err(InteractionError::Interrupted);
    }
    match get_interactive_confirmation(prompt.into(), signals)? {
        PromptOutcome::Yes => Ok(Some(true)),
        PromptOutcome::No => Ok(Some(false)),
        PromptOutcome::Interrupted => Err(InteractionError::Interrupted),
    }
}

/// Shows `prompt` and returns whether the user confirmed.
///
/// Aborts with [`ShellError::Interrupted`] when Ctrl+C is pressed or `signals`
/// is interrupted, so the calling command stops instead of skipping one file.
pub fn confirm(
    prompt: impl Into<String>,
    signals: &Signals,
    span: Span,
) -> Result<bool, ShellError> {
    match try_interaction(true, prompt, signals) {
        Ok(Some(confirmed)) => Ok(confirmed),
        Ok(None) => Ok(false),
        Err(InteractionError::Interrupted) => Err(ShellError::Interrupted { span }),
        Err(InteractionError::Io(error)) => Err(ShellError::Generic(GenericError::new_internal(
            format!("Error during interaction: {error}"),
            "could not read confirmation",
        ))),
    }
}

/// Calls `op` for every item, checking `signals` before and after each call.
///
/// An interrupt is reported as [`ShellError::Interrupted`] at `span` and stops
/// the remaining items from running.
pub fn run_interruptible<T>(
    items: &[T],
    signals: &Signals,
    span: Span,
    mut op: impl FnMut(&T) -> Result<(), ShellError>,
) -> Result<(), ShellError> {
    for item in items {
        signals.check(&span)?;
        op(item)?;
        signals.check(&span)?;
    }
    Ok(())
}

fn get_interactive_confirmation(
    prompt: String,
    signals: &Signals,
) -> Result<PromptOutcome, InteractionError> {
    enable_raw_mode()?;
    scopeguard::defer! {
        let _ = disable_raw_mode();
        let _ = execute!(io::stderr(), Show);
    }

    let mut out = io::stderr();
    confirm_loop(&prompt, signals, &mut out, || {
        if !event::poll(Duration::from_millis(100))? {
            return Ok(None);
        }
        match event::read()? {
            Event::Key(key_event) => Ok(Some(key_event)),
            _ => Ok(None),
        }
    })
}

/// Reads key presses until the prompt is answered or interrupted.
///
/// `next_key` returns `Ok(None)` when no key is available yet. Separating it
/// from the terminal keeps the confirmation logic testable without a TTY.
fn confirm_loop(
    prompt: &str,
    signals: &Signals,
    out: &mut impl Write,
    mut next_key: impl FnMut() -> io::Result<Option<KeyEvent>>,
) -> Result<PromptOutcome, InteractionError> {
    write!(out, "{prompt} [Y/N]: ")?;
    out.flush()?;

    let mut input = String::new();
    loop {
        if signals.interrupted() {
            write!(out, "\r\n")?;
            return Ok(PromptOutcome::Interrupted);
        }

        if let Some(key_event) = next_key()?
            && key_event.kind == KeyEventKind::Press
        {
            match key_outcome(&key_event, &mut input) {
                KeyOutcome::Continue => {}
                KeyOutcome::Backspace => {
                    write!(out, "\r{prompt} [Y/N]: {input}")?;
                    out.flush()?;
                }
                KeyOutcome::Yes => {
                    if key_event.code == KeyCode::Enter {
                        write!(out, "\r\n")?;
                    } else {
                        write!(out, "y\r\n")?;
                    }
                    return Ok(PromptOutcome::Yes);
                }
                KeyOutcome::No => {
                    if key_event.code == KeyCode::Enter || is_ctrl_d(&key_event) {
                        write!(out, "\r\n")?;
                    } else {
                        write!(out, "n\r\n")?;
                    }
                    return Ok(PromptOutcome::No);
                }
                KeyOutcome::Interrupted => {
                    signals.trigger();
                    write!(out, "\r\n")?;
                    return Ok(PromptOutcome::Interrupted);
                }
            }
        }
    }
}

fn is_ctrl_d(key_event: &KeyEvent) -> bool {
    key_event.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key_event.code, KeyCode::Char('d') | KeyCode::Char('D'))
}

fn key_outcome(key_event: &KeyEvent, input: &mut String) -> KeyOutcome {
    if key_event.modifiers.contains(KeyModifiers::CONTROL) && key_event.code == KeyCode::Char('c') {
        return KeyOutcome::Interrupted;
    }
    if is_ctrl_d(key_event) {
        return KeyOutcome::No;
    }

    match key_event.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => KeyOutcome::Yes,
        KeyCode::Char('n') | KeyCode::Char('N') => KeyOutcome::No,
        KeyCode::Enter => {
            if input.eq_ignore_ascii_case("y") {
                KeyOutcome::Yes
            } else if input.eq_ignore_ascii_case("n") {
                KeyOutcome::No
            } else {
                KeyOutcome::Continue
            }
        }
        KeyCode::Backspace => {
            input.pop();
            KeyOutcome::Backspace
        }
        KeyCode::Esc => KeyOutcome::No,
        _ => KeyOutcome::Continue,
    }
}

#[cfg(test)]
pub(crate) fn create_dangling_symlink(link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing-target", link)
    }
    #[cfg(windows)]
    {
        let target = link.with_file_name("missing-target");
        if std::os::windows::fs::symlink_file(&target, link).is_ok() {
            return Ok(());
        }
        // A directory junction does not need the Windows symlink privilege and
        // can also point at a missing target.
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(&target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other("failed to create a dangling junction"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::AtomicBool};

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn interrupted_signals() -> Signals {
        Signals::new(Arc::new(AtomicBool::new(true)))
    }

    #[test]
    fn ctrl_c_interrupts_confirmation() {
        let mut input = String::new();
        assert_eq!(
            key_outcome(&key(KeyCode::Char('c'), KeyModifiers::CONTROL), &mut input),
            KeyOutcome::Interrupted
        );
    }

    #[test]
    fn ctrl_d_declines_confirmation() {
        let mut input = String::new();
        assert_eq!(
            key_outcome(&key(KeyCode::Char('d'), KeyModifiers::CONTROL), &mut input),
            KeyOutcome::No
        );
    }

    #[test]
    fn prompt_declines_on_ctrl_d() {
        let result = confirm_loop("overwrite?", &Signals::empty(), &mut Vec::new(), || {
            Ok(Some(key(KeyCode::Char('d'), KeyModifiers::CONTROL)))
        });
        assert_eq!(result.ok(), Some(PromptOutcome::No));
    }

    #[test]
    fn entry_exists_includes_dangling_symlinks() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("missing");
        assert!(!entry_exists(&missing));

        let link = dir.path().join("dangling");
        if create_dangling_symlink(&link).is_err() {
            return;
        }
        assert!(!link.exists());
        assert!(entry_exists(&link));
    }

    #[test]
    fn same_file_detects_same_path_and_hard_link() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.txt");
        std::fs::write(&source, "hello").expect("write source");
        assert!(is_same_file(&source, &source));

        let link = dir.path().join("hard-link.txt");
        if std::fs::hard_link(&source, &link).is_ok() {
            assert!(is_same_file(&source, &link));
        }

        let other = dir.path().join("other.txt");
        std::fs::write(&other, "other").expect("write other");
        assert!(!is_same_file(&source, &other));
    }

    #[test]
    fn is_directory_does_not_follow_symlinks() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert!(is_directory(dir.path()));

        let link = dir.path().join("dir-link");
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(dir.path(), &link).is_ok();
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_dir(dir.path(), &link).is_ok();
        if created {
            assert!(!is_directory(&link));
        }
    }

    #[test]
    fn prompt_stops_when_signals_are_interrupted() {
        let signals = Signals::new(Arc::new(AtomicBool::new(false)));
        let mut calls = 0;
        let result = confirm_loop("overwrite?", &signals, &mut Vec::new(), || {
            calls += 1;
            if calls == 1 {
                signals.trigger();
                Ok(None)
            } else {
                Ok(Some(key(KeyCode::Char('y'), KeyModifiers::NONE)))
            }
        });
        assert_eq!(result.ok(), Some(PromptOutcome::Interrupted));
        assert_eq!(calls, 1);
    }

    #[test]
    fn prompt_checks_signals_before_reading_keys() {
        let signals = interrupted_signals();
        let mut calls = 0;
        let result = confirm_loop("overwrite?", &signals, &mut Vec::new(), || {
            calls += 1;
            Ok(Some(key(KeyCode::Char('y'), KeyModifiers::NONE)))
        });
        assert_eq!(result.ok(), Some(PromptOutcome::Interrupted));
        assert_eq!(calls, 0);
    }

    #[test]
    fn interaction_with_interrupted_signals_does_not_touch_the_terminal() {
        let result = try_interaction(true, "overwrite?", &interrupted_signals());
        assert!(matches!(result, Err(InteractionError::Interrupted)));
    }

    #[test]
    fn confirm_reports_interrupt_as_shell_interrupted() {
        let result = confirm("overwrite?", &interrupted_signals(), Span::test_data());
        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
    }

    #[test]
    fn run_interruptible_stops_after_the_interrupt() {
        let signals = Signals::new(Arc::new(AtomicBool::new(false)));
        let mut seen = Vec::new();
        let result = run_interruptible(&[1, 2, 3], &signals, Span::test_data(), |item| {
            seen.push(*item);
            if *item == 1 {
                signals.trigger();
            }
            Ok(())
        });
        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert_eq!(seen, vec![1]);
    }
}
