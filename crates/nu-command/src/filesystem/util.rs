use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode},
};
use nu_protocol::{ShellError, Span};
use std::{
    borrow::Cow,
    error::Error,
    io::{self, Write},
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

fn collapse_runs(pattern: &str, is_sep: fn(char) -> bool) -> Cow<'_, str> {
    let mut chars = pattern.chars();
    let (c0, c1, c2) = (chars.next(), chars.next(), chars.next());
    // Preserve a leading two-separator UNC prefix (e.g. `//server/share` or `\server\share`),
    // while collapsing three or more leading separators.
    let keep_unc =
        matches!((c0, c1), (Some(a), Some(b)) if is_sep(a) && is_sep(b)) && !c2.is_some_and(is_sep);
    let prefix_len = if keep_unc {
        c0.map_or(0, char::len_utf8) + c1.map_or(0, char::len_utf8)
    } else {
        0
    };

    let rest = &pattern[prefix_len..];
    let mut prev_sep = false;
    let mut has_dup = false;
    for ch in rest.chars() {
        let sep = is_sep(ch);
        if sep && prev_sep {
            has_dup = true;
            break;
        }
        prev_sep = sep;
    }
    if !has_dup {
        return Cow::Borrowed(pattern);
    }

    let mut out = String::with_capacity(pattern.len());
    out.push_str(&pattern[..prefix_len]);
    let mut prev_sep = false;
    for ch in rest.chars() {
        let sep = is_sep(ch);
        if sep && prev_sep {
            continue;
        }
        out.push(ch);
        prev_sep = sep;
    }
    Cow::Owned(out)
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

#[cfg(test)]
mod tests {
    use super::{collapse_repeated_separators, collapse_repeated_slashes};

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
}
