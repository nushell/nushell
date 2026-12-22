use crossterm::{
    cursor::Show,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode},
};
use nu_protocol::engine::EngineState;
use std::{
    error::Error,
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Note, for whoever watches what a run reads (completion's providers), what looking for
/// `pattern` under `cwd` reads: the path it names, whether or not there is anything at it, or
/// the directory its glob lists from, which is what comes before its first component with glob
/// syntax. A glob that matches below that directory (`**`, `*/x`, `{a,b}/x`) reads the tree
/// below it, any other only what the directory holds.
pub fn record_pattern_read(engine_state: &EngineState, cwd: &Path, pattern: &str) {
    if !engine_state.is_watching_file_reads() {
        return;
    }
    let mut base = PathBuf::new();
    let mut components = Path::new(pattern).components();
    let mut deep = false;
    while let Some(component) = components.next() {
        let text = component.as_os_str().to_string_lossy();
        // Braces are read as a glob whichever backend reads them, as `glob` always expands them:
        // a directory with one in its name is only looked at more often than it needs to be.
        if nu_glob::is_glob(&text) || text.contains('{') {
            deep = text.contains("**") || components.next().is_some();
            break;
        }
        base.push(component);
    }
    let base = nu_path::expand_path_with(base, cwd, true);
    match deep {
        true => engine_state.record_tree_read(&base),
        false => engine_state.record_file_read(&base),
    }
}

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
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_pattern_reads_the_directory_it_lists_from_and_below_it_only_when_it_descends() {
        let mut engine_state = EngineState::new();
        let cwd = Path::new("/work");
        let reads = Arc::new(Mutex::new(Vec::new()));
        let noted = Arc::clone(&reads);
        engine_state.watch_file_reads(Arc::new(move |path, deep| {
            noted
                .lock()
                .expect("unpoisoned")
                .push((path.to_owned(), deep));
        }));
        for (pattern, read, deep) in [
            ("Cargo.toml", "Cargo.toml", false),
            ("src/*.rs", "src", false),
            ("src/{a,b}.rs", "src", false),
            ("crates/**/*.toml", "crates", true),
            ("docs/*/index.md", "docs", true),
            ("docs/{en,de}/index.md", "docs", true),
        ] {
            record_pattern_read(&engine_state, cwd, pattern);
            let noted = reads.lock().expect("unpoisoned").pop();
            assert_eq!(noted, Some((cwd.join(read), deep)), "{pattern}");
        }
    }
}
