use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode},
};
use nu_protocol::{ShellError, Signals, Span, shell_error::generic::GenericError};
use std::{
    borrow::Cow,
    collections::HashSet,
    error::Error,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};
use uucore::display::Quotable;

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
        if event::poll(std::time::Duration::from_millis(100))?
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
                KeyCode::Char('d') if key_event.modifiers.contains(KeyModifiers::CONTROL) => {
                    eprint!("\r\n");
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

/// Collapse each run of separators into one. Exactly two leading separators stay, since they
/// start a UNC path (`//server/share`, `\\server\share`).
fn collapse_runs(pattern: &str, is_sep: fn(char) -> bool) -> Cow<'_, str> {
    let mut chars = pattern.chars();
    let keep_unc = matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some(a), Some(b), c) if is_sep(a) && is_sep(b) && !c.is_some_and(is_sep)
    );
    let mut prev_sep = false;
    let mut out = String::with_capacity(pattern.len());
    for (i, ch) in pattern.chars().enumerate() {
        let sep = is_sep(ch);
        if !(sep && prev_sep) || (keep_unc && i == 1) {
            out.push(ch);
        }
        prev_sep = sep;
    }
    if out.len() == pattern.len() {
        Cow::Borrowed(pattern)
    } else {
        Cow::Owned(out)
    }
}

/// Collapse consecutive `/` characters while keeping a leading `//` UNC prefix intact.
///
/// Used for `wax` glob patterns, where `/` is always the path separator and `\` is an escape.
pub(super) fn collapse_repeated_slashes(pattern: &str) -> Cow<'_, str> {
    collapse_runs(pattern, |ch| ch == '/')
}

/// Collapse consecutive path separators while keeping a leading two-separator UNC prefix intact.
///
/// Used where commands build `nu_glob::Pattern` or `DcPattern` values so `Pattern::new("a//b")`
/// itself preserves its literal string-matching semantics.
pub(super) fn collapse_repeated_separators(pattern: &str) -> Cow<'_, str> {
    collapse_runs(pattern, std::path::is_separator)
}

/// Asks whether `command` may overwrite `dest`.
pub(super) fn confirm_overwrite(
    command: &str,
    dest: &Path,
    span: Span,
) -> Result<bool, ShellError> {
    // Quoting also escapes control characters, which could change what the terminal shows.
    let name = dest.quote();
    let prompt = match read_only_mode(dest) {
        Some(mode) => format!("{command}: replace {name}, overriding mode {mode}?"),
        None => format!("{command}: overwrite {name}?"),
    };
    if !io::stdin().is_terminal() {
        // Raw mode needs a terminal, so read a piped answer the way uutils does.
        eprint!("{prompt} ");
        return Ok(uucore::read_yes());
    }
    let (interaction, confirmed) = try_interaction(true, prompt, span)?;
    interaction.map_err(|err| {
        ShellError::Generic(GenericError::new_internal(
            format!("Error during interaction: {err}"),
            "could not read confirmation",
        ))
    })?;
    Ok(confirmed)
}

/// The mode of `path`, like `0444 (r--r--r--)`, if its owner can't write to it.
#[cfg(unix)]
fn read_only_mode(path: &Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = path.metadata().ok()?.permissions().mode();
    let permissions = uucore::fs::display_permissions_unix(mode, false);
    (mode & 0o200 == 0).then(|| format!("{:04o} ({permissions})", mode & 0o7777))
}

/// uutils only mentions the mode on Unix.
#[cfg(not(unix))]
fn read_only_mode(_: &Path) -> Option<String> {
    None
}

/// Runs `op` for each item and stops at Ctrl+C. Any other error doesn't stop the remaining items;
/// the first one is returned at the end.
pub(super) fn run_interruptible<T>(
    items: impl IntoIterator<Item = T>,
    signals: &Signals,
    span: Span,
    mut op: impl FnMut(T) -> Result<(), ShellError>,
) -> Result<(), ShellError> {
    let mut result = Ok(());
    for item in items {
        signals.check(&span)?;
        match op(item) {
            Err(err @ ShellError::Interrupted { .. }) => return Err(err),
            outcome => result = result.and(outcome),
        }
    }
    signals.check(&span)?;
    result
}

/// Whether two of `sources` can end up under the same name in the target directory.
///
/// uutils refuses to overwrite, or to write through a symlink, that the same call created. It can
/// only do that when it gets such sources in one call. Case is ignored because the target's
/// filesystem may ignore it.
pub(super) fn names_may_collide(sources: &[PathBuf]) -> bool {
    let mut names = HashSet::new();
    sources.len() > 1
        && !sources.iter().all(|source| {
            !ends_with_dot(source)
                && source
                    .file_name()
                    .is_some_and(|name| names.insert(name.to_string_lossy().to_lowercase()))
        })
}

/// Whether `path` ends in a `.` component, like `dir/.`. `Path` hides that component.
pub(super) fn ends_with_dot(path: &Path) -> bool {
    path.as_os_str()
        .to_string_lossy()
        .rsplit(std::path::is_separator)
        .next()
        == Some(".")
}

/// Whether `path` is an existing entry, including a dangling symlink.
pub(super) fn entry_exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Whether `path` is a directory and not a symlink to one.
pub(super) fn is_directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_repeated_slashes_preserves_unc_and_collapses_interior_runs() {
        assert_eq!(collapse_repeated_slashes("**//*.txt"), "**/*.txt");
        assert_eq!(collapse_repeated_slashes("**///b.txt"), "**/b.txt");
        assert_eq!(collapse_repeated_slashes("sub//"), "sub/");
        assert_eq!(collapse_repeated_slashes("//"), "//");
        assert_eq!(
            collapse_repeated_slashes("//server//share//*.txt"),
            "//server/share/*.txt"
        );
        assert_eq!(collapse_repeated_slashes("///a//b"), "/a/b");
        assert_eq!(
            collapse_repeated_slashes(r"C\://Users//a.txt"),
            r"C\:/Users/a.txt"
        );
        assert_eq!(collapse_repeated_slashes(r"a/\/b"), r"a/\/b");
    }

    #[test]
    fn collapse_repeated_separators_matches_platform_separators() {
        assert_eq!(collapse_repeated_separators("**//*.rs"), "**/*.rs");
        assert_eq!(
            collapse_repeated_separators("//server//share//b.txt"),
            "//server/share/b.txt"
        );
        #[cfg(windows)]
        {
            assert_eq!(
                collapse_repeated_separators(r"\\server\\share\\b.txt"),
                r"\\server\share\b.txt"
            );
            assert_eq!(collapse_repeated_separators(r"C:\a\\b"), r"C:\a\b");
        }
    }

    #[test]
    fn only_an_interrupt_stops_the_remaining_items() {
        let span = Span::test_data();
        let mut seen = vec![];
        let result = run_interruptible([1, 2, 3, 4], &Signals::empty(), span, |item| {
            seen.push(item);
            match item {
                1 => Err(ShellError::NushellFailed { msg: "x".into() }),
                3 => Err(ShellError::Interrupted { span }),
                _ => Ok(()),
            }
        });
        assert!(matches!(result, Err(ShellError::Interrupted { .. })));
        assert_eq!(seen, [1, 2, 3]);
    }

    #[test]
    fn finds_names_that_may_collide() {
        let collide = |sources: &[&str]| {
            names_may_collide(&sources.iter().map(PathBuf::from).collect::<Vec<_>>())
        };
        assert!(collide(&["a/x", "b/x"]));
        assert!(collide(&["a/Sub", "b/sub"]));
        assert!(collide(&["a/.", "b"]));
        assert!(!collide(&["a/x", "b/y"]));
        assert!(!collide(&["a/."]));
    }
}
