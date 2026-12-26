use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode},
};
use nu_protocol::{ShellError, Signals, Span, shell_error::generic::GenericError};
use std::{
    error::Error,
    io::{self, BufRead, IsTerminal, Write},
    path::Path,
    time::Duration,
};

type Interaction = Result<Option<bool>, Box<dyn Error>>;

/// Ask for confirmation if `interactive` is set.
///
/// Returns [`ShellError::Interrupted`] if the user presses Ctrl+C, so that the caller stops
/// instead of treating it as a "no" to this one question.
pub fn try_interaction(
    interactive: bool,
    prompt: String,
    span: Span,
) -> Result<(Interaction, bool), ShellError> {
    let interaction = if interactive {
        match get_interactive_confirmation(prompt) {
            Ok(Answer::Yes) => Ok(Some(true)),
            Ok(Answer::No) => Ok(Some(false)),
            Ok(Answer::Interrupted) => return Err(ShellError::Interrupted { span }),
            Err(e) => Err(e),
        }
    } else {
        Ok(None)
    };

    let confirmed = match interaction {
        Ok(maybe_input) => maybe_input.unwrap_or(false),
        Err(_) => false,
    };

    Ok((interaction, confirmed))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Yes,
    No,
    Interrupted,
}

fn get_interactive_confirmation(prompt: String) -> Result<Answer, Box<dyn Error>> {
    let mut stderr = io::stderr();

    // Enable raw mode before asking, so that a key pressed right after the prompt appears
    // is not missed
    enable_raw_mode()?;
    scopeguard::defer! {
        let _ = disable_raw_mode();
        let _ = execute!(io::stderr(), Show);
    }

    // Print prompt
    eprint!("{} [Y/N]: ", prompt);
    stderr.flush()?;

    let mut input = String::new();

    loop {
        // Only react to key presses. On Windows, crossterm also reports the
        // release of each key, which would otherwise answer the next prompt.
        if event::poll(Duration::from_millis(100))?
            && let Event::Key(key_event) = event::read()?
            && key_event.kind == KeyEventKind::Press
        {
            // Raw mode turns off SIGINT, so Ctrl+C arrives as a key press
            if key_event.modifiers.contains(KeyModifiers::CONTROL)
                && key_event.code == KeyCode::Char('c')
            {
                eprint!("\r\n");
                return Ok(Answer::Interrupted);
            }

            match key_event.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    eprint!("y\r\n");
                    return Ok(Answer::Yes);
                }
                KeyCode::Char('n') | KeyCode::Char('N') => {
                    eprint!("n\r\n");
                    return Ok(Answer::No);
                }
                KeyCode::Enter => {
                    // Validate current input
                    if input.eq_ignore_ascii_case("y") {
                        eprint!("\r\n");
                        return Ok(Answer::Yes);
                    } else if input.eq_ignore_ascii_case("n") {
                        eprint!("\r\n");
                        return Ok(Answer::No);
                    }
                    // Invalid input, continue waiting
                }
                KeyCode::Backspace => {
                    if !input.is_empty() {
                        input.pop();
                        // Clear and reprint
                        eprint!("\r{} [Y/N]: {}", prompt, input);
                        stderr.flush()?;
                    }
                }
                KeyCode::Esc => {
                    eprint!("\r\n");
                    return Ok(Answer::No);
                }
                _ => {}
            }
        }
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

/// Returns whether `source` and `dest` refer to the same underlying filesystem
/// entry without following symlinks (`paths_refer_to_same_file(..., false)`),
/// returning `true` for identical paths, case aliases, and hard links to the
/// same inode.
pub fn is_same_entry(source: &Path, dest: &Path) -> bool {
    source == dest || uucore::fs::paths_refer_to_same_file(source, dest, false)
}

/// Returns whether `source` and `dest` refer to the same file.
///
/// Reads metadata only: `same_file` opens both paths, and opening a FIFO blocks.
#[cfg(unix)]
pub fn is_same_file(source: &Path, dest: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (source.metadata(), dest.metadata()) {
        (Ok(source), Ok(dest)) => (source.dev(), source.ino()) == (dest.dev(), dest.ino()),
        _ => source == dest,
    }
}

/// Returns whether `source` and `dest` refer to the same file.
#[cfg(not(unix))]
pub fn is_same_file(source: &Path, dest: &Path) -> bool {
    source == dest || same_file::is_same_file(source, dest).unwrap_or(false)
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
    if signals.interrupted() {
        return Err(ShellError::Interrupted { span });
    }
    match confirm_interactive(&prompt.into(), signals) {
        Ok(Answer::Yes) => Ok(true),
        Ok(Answer::No) => Ok(false),
        Ok(Answer::Interrupted) => Err(ShellError::Interrupted { span }),
        Err(error) => Err(ShellError::Generic(GenericError::new_internal(
            format!("Error during interaction: {error}"),
            "could not read confirmation",
        ))),
    }
}

/// Prompts the user to confirm overwriting `dest` for `command`.
pub(super) fn confirm_overwrite(
    command: &str,
    dest: &Path,
    signals: &Signals,
    span: Span,
) -> Result<bool, ShellError> {
    confirm(
        format!("{command}: overwrite '{}'?", dest.display()),
        signals,
        span,
    )
}

/// Builds the error returned when a later source would overwrite a file
/// already created by the same `cp` or `mv` invocation.
pub(super) fn will_not_overwrite_just_created(
    dest: &Path,
    source: &Path,
    span: Span,
) -> ShellError {
    ShellError::Generic(GenericError::new(
        format!(
            "will not overwrite just-created '{}' with '{}'",
            dest.display(),
            source.display()
        ),
        "will not overwrite just-created file",
        span,
    ))
}

/// Calls `op` for every item, checking `signals` before and after each call.
///
/// An interrupt is reported as [`ShellError::Interrupted`] at `span` and stops
/// the remaining items immediately. Any other error is recorded and the
/// remaining items still run; the first non-interrupt error is returned at the
/// end.
pub fn run_interruptible<T>(
    items: &[T],
    signals: &Signals,
    span: Span,
    mut op: impl FnMut(&T) -> Result<(), ShellError>,
) -> Result<(), ShellError> {
    let mut first_error = None;
    for item in items {
        signals.check(&span)?;
        if let Err(err) = op(item) {
            if matches!(err, ShellError::Interrupted { .. }) {
                return Err(err);
            }
            if first_error.is_none() {
                first_error = Some(err);
            }
        }
        signals.check(&span)?;
    }
    first_error.map_or(Ok(()), Err)
}

/// Prompts interactively via the terminal, or reads a single line when stdin is not a TTY.
fn confirm_interactive(prompt: &str, signals: &Signals) -> io::Result<Answer> {
    let mut out = io::stderr();
    if !io::stdin().is_terminal() {
        let mut stdin = io::stdin().lock();
        return confirm_from_reader(prompt, signals, &mut stdin, &mut out);
    }

    enable_raw_mode()?;
    scopeguard::defer! {
        let _ = disable_raw_mode();
        let _ = execute!(io::stderr(), Show);
    }

    confirm_loop(prompt, signals, &mut out, || {
        if !event::poll(Duration::from_millis(100))? {
            return Ok(None);
        }
        match event::read()? {
            Event::Key(key_event) => Ok(Some(key_event)),
            _ => Ok(None),
        }
    })
}

/// Reads a single line answer when stdin is piped or redirected (not a TTY).
fn confirm_from_reader(
    prompt: &str,
    signals: &Signals,
    reader: &mut impl BufRead,
    out: &mut impl Write,
) -> io::Result<Answer> {
    if signals.interrupted() {
        return Ok(Answer::Interrupted);
    }
    write!(out, "{prompt} [Y/N]: ")?;
    out.flush()?;

    let mut line = String::new();
    let bytes_read = match reader.read_line(&mut line) {
        Ok(n) => n,
        Err(_) if signals.interrupted() => return Ok(Answer::Interrupted),
        Err(err) => return Err(err),
    };
    if signals.interrupted() {
        return Ok(Answer::Interrupted);
    }
    if bytes_read == 0 {
        return Ok(Answer::No);
    }
    if matches!(line.chars().next(), Some('y' | 'Y')) {
        Ok(Answer::Yes)
    } else {
        Ok(Answer::No)
    }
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
) -> io::Result<Answer> {
    write!(out, "{prompt} [Y/N]: ")?;
    out.flush()?;

    let (answer, echo) = loop {
        if signals.interrupted() {
            break (Answer::Interrupted, "");
        }
        let key_event = match next_key() {
            Ok(Some(key_event)) if key_event.kind == KeyEventKind::Press => key_event,
            Ok(_) => continue,
            Err(_) if signals.interrupted() => break (Answer::Interrupted, ""),
            Err(err) => return Err(err),
        };
        if let Some((answer, echo)) = key_outcome(&key_event) {
            if answer == Answer::Interrupted {
                signals.trigger();
            }
            break (answer, echo);
        }
    };
    write!(out, "{echo}\r\n")?;
    out.flush()?;
    Ok(answer)
}

/// Returns the answer for a key press and the text to echo, or `None` to keep waiting.
fn key_outcome(key_event: &KeyEvent) -> Option<(Answer, &'static str)> {
    let has_ctrl = key_event.modifiers.contains(KeyModifiers::CONTROL);
    let has_ctrl_or_alt = key_event
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);

    match key_event.code {
        KeyCode::Char('c' | 'C') if has_ctrl => Some((Answer::Interrupted, "")),
        KeyCode::Char('d' | 'D') if has_ctrl => Some((Answer::No, "")),
        KeyCode::Char('y' | 'Y') if !has_ctrl_or_alt => Some((Answer::Yes, "y")),
        KeyCode::Char('n' | 'N') if !has_ctrl_or_alt => Some((Answer::No, "n")),
        KeyCode::Esc => Some((Answer::No, "")),
        _ => None,
    }
}

/// Returns a [`Signals`] handle that is already interrupted.
#[cfg(test)]
pub(super) fn interrupted_signals() -> Signals {
    Signals::new(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
        true,
    )))
}

/// Fails a prompt quickly if one is shown, instead of blocking on the TTY.
#[cfg(test)]
pub(super) fn signals_interrupted_later() -> Signals {
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let signals = Signals::new(flag.clone());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    signals
}

/// Creates a Windows directory junction pointing `link` at `target`.
#[cfg(all(test, windows))]
pub(super) fn create_junction(target: &Path, link: &Path) -> io::Result<()> {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("failed to create a junction"))
    }
}

/// Creates a dangling symlink (or Windows junction) at `link`.
#[cfg(all(test, any(unix, windows)))]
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
        create_junction(&target, link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::{Arc, atomic::AtomicBool};

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn key_outcomes_match_expected_semantics() {
        assert_eq!(
            key_outcome(&key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Some((Answer::Interrupted, ""))
        );
        assert_eq!(
            key_outcome(&key(KeyCode::Char('Y'), KeyModifiers::SHIFT)),
            Some((Answer::Yes, "y"))
        );
        assert_eq!(key_outcome(&key(KeyCode::Enter, KeyModifiers::NONE)), None);
        assert_eq!(
            key_outcome(&key(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            None
        );
    }

    #[test]
    fn prompt_declines_on_ctrl_d_and_esc_without_echoing_n() {
        for key_event in [
            key(KeyCode::Char('d'), KeyModifiers::CONTROL),
            key(KeyCode::Esc, KeyModifiers::NONE),
        ] {
            let mut out = Vec::new();
            let result = confirm_loop("overwrite?", &Signals::empty(), &mut out, || {
                Ok(Some(key_event))
            });
            assert_eq!(result.ok(), Some(Answer::No));
            assert_eq!(out, b"overwrite? [Y/N]: \r\n");
        }
    }

    #[test]
    fn prompt_echoes_y_and_n_on_char_keys() {
        let mut out = Vec::new();
        let result = confirm_loop("overwrite?", &Signals::empty(), &mut out, || {
            Ok(Some(key(KeyCode::Char('y'), KeyModifiers::NONE)))
        });
        assert_eq!(result.ok(), Some(Answer::Yes));
        assert_eq!(out, b"overwrite? [Y/N]: y\r\n");

        let mut out = Vec::new();
        let result = confirm_loop("overwrite?", &Signals::empty(), &mut out, || {
            Ok(Some(key(KeyCode::Char('n'), KeyModifiers::NONE)))
        });
        assert_eq!(result.ok(), Some(Answer::No));
        assert_eq!(out, b"overwrite? [Y/N]: n\r\n");
    }

    #[test]
    fn confirm_from_reader_handles_piped_answers_and_eof() {
        for (input, expected) in [
            ("y\n", Answer::Yes),
            ("yes\n", Answer::Yes),
            ("Y\r\n", Answer::Yes),
            ("  y\n", Answer::No),
            ("  Y\r\n", Answer::No),
            ("n\n", Answer::No),
            ("no\n", Answer::No),
            ("\n", Answer::No),
            ("", Answer::No),
        ] {
            let mut reader = Cursor::new(input.as_bytes());
            let mut out = Vec::new();
            let result =
                confirm_from_reader("overwrite?", &Signals::empty(), &mut reader, &mut out);
            assert_eq!(result.ok(), Some(expected), "input: {input:?}");
            assert_eq!(out, b"overwrite? [Y/N]: ");
        }
    }

    #[test]
    fn confirm_from_reader_honors_interrupted_signals() {
        let mut reader = Cursor::new(b"y\n".as_slice());
        let mut out = Vec::new();
        let result =
            confirm_from_reader("overwrite?", &interrupted_signals(), &mut reader, &mut out);
        assert_eq!(result.ok(), Some(Answer::Interrupted));
        assert!(out.is_empty());
    }

    #[cfg(any(unix, windows))]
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

    #[cfg(any(unix, windows))]
    #[test]
    fn same_entry_compares_non_followed_identity() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("target.txt");
        std::fs::write(&target, "hello").expect("write target");
        let link1 = dir.path().join("Link");
        let link2 = dir.path().join("other-link");

        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&target, &link1).is_ok()
            && std::os::unix::fs::symlink(&target, &link2).is_ok();
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&target, &link1).is_ok()
            && std::os::windows::fs::symlink_file(&target, &link2).is_ok();
        if !created {
            return;
        }

        assert!(is_same_entry(&link1, &link1));
        assert!(!is_same_entry(&link1, &link2));
        assert!(!is_same_entry(&link1, &target));

        let alias = dir.path().join("link");
        if alias.is_symlink() {
            assert!(is_same_entry(&link1, &alias));
        }
    }

    #[cfg(any(unix, windows))]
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
        assert_eq!(result.ok(), Some(Answer::Interrupted));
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
        assert_eq!(result.ok(), Some(Answer::Interrupted));
        assert_eq!(calls, 0);
    }

    #[test]
    fn prompt_treats_eintr_with_interrupted_signals_as_interrupted() {
        let signals = Signals::new(Arc::new(AtomicBool::new(false)));
        let result = confirm_loop("overwrite?", &signals, &mut Vec::new(), || {
            signals.trigger();
            Err(io::Error::new(io::ErrorKind::Interrupted, "SIGINT"))
        });
        assert_eq!(result.ok(), Some(Answer::Interrupted));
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

    #[test]
    fn run_interruptible_continues_after_non_interrupt_error() {
        let mut seen = Vec::new();
        let result = run_interruptible(&[1, 2, 3], &Signals::empty(), Span::test_data(), |item| {
            seen.push(*item);
            if *item == 2 {
                return Err(ShellError::Generic(GenericError::new(
                    "boom",
                    "boom",
                    Span::test_data(),
                )));
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(seen, vec![1, 2, 3]);
    }
}
