use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode},
};
use nu_engine::command_prelude::*;
use std::{
    error::Error,
    io::{self, Write},
};

pub fn try_interaction(
    interactive: bool,
    prompt: String,
) -> (Result<Option<bool>, Box<dyn Error>>, bool) {
    let interaction = if interactive {
        match get_interactive_confirmation(prompt) {
            Ok(i) => Ok(Some(i)),
            Err(e) => Err(e),
        }
    } else {
        Ok(None)
    };

    let confirmed = match interaction {
        Ok(maybe_input) => maybe_input.unwrap_or(false),
        Err(_) => false,
    };

    (interaction, confirmed)
}

fn get_interactive_confirmation(prompt: String) -> Result<bool, Box<dyn Error>> {
    let mut stderr = io::stderr();

    // Print prompt
    eprint!("{} [Y/N]: ", prompt);
    stderr.flush()?;

    enable_raw_mode()?;
    scopeguard::defer! {
        let _ = disable_raw_mode();
        let _ = execute!(io::stderr(), Show);
    }

    let mut input = String::new();

    loop {
        // Only react to key presses. On Windows, crossterm also reports the
        // release of each key, which would otherwise answer the next prompt.
        if event::poll(std::time::Duration::from_millis(100))?
            && let Event::Key(key_event) = event::read()?
            && key_event.kind == KeyEventKind::Press
        {
            // Handle Ctrl+C
            if key_event.modifiers.contains(KeyModifiers::CONTROL)
                && key_event.code == KeyCode::Char('c')
            {
                eprint!("\r\n");
                return Ok(false);
            }

            match key_event.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    eprint!("y\r\n");
                    return Ok(true);
                }
                KeyCode::Char('n') | KeyCode::Char('N') => {
                    eprint!("n\r\n");
                    return Ok(false);
                }
                KeyCode::Enter => {
                    // Validate current input
                    if input.eq_ignore_ascii_case("y") {
                        eprint!("\r\n");
                        return Ok(true);
                    } else if input.eq_ignore_ascii_case("n") {
                        eprint!("\r\n");
                        return Ok(false);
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
                    return Ok(false);
                }
                _ => {}
            }
        }
    }
}

/// Extract and parse the optional `--mode` flag as a Unix permission bitmask.
pub(crate) fn get_mode_flag(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<Option<u32>, ShellError> {
    call.get_flag::<Spanned<String>>(engine_state, stack, "mode")?
        .map(|Spanned { item, span }| {
            parse_mode(&item).ok_or_else(|| ShellError::IncorrectValue {
                msg: format!(
                    "Invalid mode '{item}': expected octal permissions (e.g. '644', '755', '0o600') or 9-character symbolic permissions (e.g. 'rw-r--r--')"
                ),
                val_span: span,
                call_span: call.head,
            })
        })
        .transpose()
}

/// Parse Unix file/directory creation permissions from octal (`644`, `0644`, `0o644`)
/// or 9-character `rwx` triplets (`rw-r--r--`, `rwxr-xr-x`, including `s`/`S`/`t`/`T`).
pub(crate) fn parse_mode(mode: &str) -> Option<u32> {
    let octal = mode
        .strip_prefix("0o")
        .or_else(|| mode.strip_prefix("0O"))
        .unwrap_or(mode);
    if !octal.is_empty() && octal.bytes().all(|b| matches!(b, b'0'..=b'7')) {
        return u32::from_str_radix(octal, 8).ok().filter(|&m| m <= 0o7777);
    }

    parse_rwx_mode(mode)
}

fn parse_rwx_mode(mode: &str) -> Option<u32> {
    let bytes = mode.as_bytes();
    if bytes.len() != 9 {
        return None;
    }

    let triplets = [
        (&bytes[0..3], 6u32, b's', b'S', 0o4000u32),
        (&bytes[3..6], 3u32, b's', b'S', 0o2000u32),
        (&bytes[6..9], 0u32, b't', b'T', 0o1000u32),
    ];

    let mut result = 0u32;
    for (chunk, shift, exec_special, noexec_special, special_bit) in triplets {
        match chunk[0] {
            b'r' => result |= 0o4 << shift,
            b'-' => {}
            _ => return None,
        }
        match chunk[1] {
            b'w' => result |= 0o2 << shift,
            b'-' => {}
            _ => return None,
        }
        match chunk[2] {
            b'x' => result |= 0o1 << shift,
            b'-' => {}
            b if b == exec_special => result |= (0o1 << shift) | special_bit,
            b if b == noexec_special => result |= special_bit,
            _ => return None,
        }
    }

    Some(result)
}

#[cfg(test)]
mod tests {
    use super::parse_mode;

    #[test]
    fn parses_valid_octal_modes() {
        assert_eq!(parse_mode("0"), Some(0o000));
        assert_eq!(parse_mode("600"), Some(0o600));
        assert_eq!(parse_mode("0644"), Some(0o644));
        assert_eq!(parse_mode("0o755"), Some(0o755));
        assert_eq!(parse_mode("0O750"), Some(0o750));
        assert_eq!(parse_mode("4755"), Some(0o4755));
        assert_eq!(parse_mode("7777"), Some(0o7777));
    }

    #[test]
    fn parses_valid_rwx_modes() {
        assert_eq!(parse_mode("---------"), Some(0o000));
        assert_eq!(parse_mode("rw-------"), Some(0o600));
        assert_eq!(parse_mode("rw-r--r--"), Some(0o644));
        assert_eq!(parse_mode("rwxr-xr-x"), Some(0o755));
        assert_eq!(parse_mode("rwsrwsrwt"), Some(0o7777));
        assert_eq!(parse_mode("rwSr-Sr-T"), Some(0o7644));
    }

    #[test]
    fn rejects_invalid_modes() {
        for invalid in [
            "",
            "0o",
            "0O",
            "8",
            "789",
            "10000",
            "+644",
            "-644",
            " 644",
            "644 ",
            "rwx",
            "rwxr-xr-s",
            "rwtr-xr-x",
            "u+x",
            "abc",
        ] {
            assert_eq!(parse_mode(invalid), None, "should reject {invalid:?}");
        }
    }
}
