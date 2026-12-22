use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode},
};
use nu_protocol::{ShellError, Span};
use std::{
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
