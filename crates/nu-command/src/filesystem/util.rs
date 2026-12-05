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

/// Note, for whoever watches what a run reads (completion's providers), the directory a glob
/// `pattern` lists from: its leading components without glob characters, under `cwd`. A
/// pattern that matches below that directory (`**`, `*/x`) reads the tree below it, any other
/// only what the directory holds.
pub fn record_glob_read(engine_state: &EngineState, cwd: &Path, pattern: &str) {
    if !engine_state.is_watching_file_reads() {
        return;
    }
    let mut base = PathBuf::new();
    let mut components = Path::new(pattern).components();
    let mut deep = false;
    while let Some(component) = components.next() {
        let text = component.as_os_str().to_string_lossy();
        if nu_glob::is_glob(&text) {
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
    fn a_glob_read_is_noted_only_while_watched_and_deep_only_when_it_descends() {
        let mut engine_state = EngineState::new();
        let cwd = Path::new("/work");
        record_glob_read(&engine_state, cwd, "*.rs");
        assert!(!engine_state.is_watching_file_reads());
        let reads = Arc::new(Mutex::new(Vec::new()));
        let noted = Arc::clone(&reads);
        engine_state.watch_file_reads(Arc::new(move |path, deep| {
            noted
                .lock()
                .expect("unpoisoned")
                .push((path.to_owned(), deep));
        }));
        record_glob_read(&engine_state, cwd, "src/*.rs");
        record_glob_read(&engine_state, cwd, "crates/**/*.toml");
        record_glob_read(&engine_state, cwd, "docs/*/index.md");
        let read = |path: &str, deep| (cwd.join(path), deep);
        assert_eq!(
            *reads.lock().expect("unpoisoned"),
            vec![read("src", false), read("crates", true), read("docs", true)]
        );
    }
}
