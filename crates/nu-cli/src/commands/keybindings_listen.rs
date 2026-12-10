use crossterm::{
    QueueableCommand, event::Event, event::KeyCode, event::KeyEvent, execute, terminal,
};
use nu_engine::command_prelude::*;
use nu_protocol::{
    Config,
    shell_error::{generic::GenericError, io::IoError},
};
use std::io::{Write, stdout};

#[derive(Clone)]
pub struct KeybindingsListen;

impl Command for KeybindingsListen {
    fn name(&self) -> &str {
        "keybindings listen"
    }

    fn description(&self) -> &str {
        "Get input from the user."
    }

    fn extra_description(&self) -> &str {
        "This is an internal debugging tool. For better output, try `input listen --types [key]`"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .category(Category::Platform)
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .allow_variants_without_examples(true)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        stack.require_stdin(call.head)?;
        input.wait_for_child(engine_state);
        println!("Type any key combination to see key details. Press ESC to abort.");

        match print_events(&stack.get_config(engine_state), call.head) {
            Ok(v) => Ok(v.into_pipeline_data()),
            Err(e) => {
                terminal::disable_raw_mode()
                    .map_err(|err| IoError::new_internal(err, "Could not disable raw mode"))?;
                Err(ShellError::Generic(
                    GenericError::new_internal("Error with input", "").with_help(e.to_string()),
                ))
            }
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "See how Nushell receives each key combination; press Esc to stop.",
                example: "keybindings listen",
                result: None,
            },
            Example {
                description: "Turn on the kitty keyboard protocol first to see the extra details it reports.",
                example: "$env.config.use_kitty_protocol = true; keybindings listen",
                result: None,
            },
            Example {
                description: "Keep a script working when no terminal is attached to listen on.",
                example: r#"try { keybindings listen } catch { "terminal unavailable" }"#,
                result: None,
            },
        ]
    }
}

pub fn print_events(config: &Config, span: Span) -> Result<Value, ShellError> {
    stdout()
        .flush()
        .map_err(|err| IoError::new_internal(err, "Could not flush stdout"))?;
    terminal::enable_raw_mode()
        .map_err(|err| IoError::new_internal(err, "Could not enable raw mode"))?;

    if config.use_kitty_protocol {
        if let Ok(false) = crossterm::terminal::supports_keyboard_enhancement() {
            println!("WARN: The terminal doesn't support use_kitty_protocol config.\r");
        }

        // enable kitty protocol
        //
        // Note that, currently, only the following support this protocol:
        // * [kitty terminal](https://sw.kovidgoyal.net/kitty/)
        // * [foot terminal](https://codeberg.org/dnkl/foot/issues/319)
        // * [WezTerm terminal](https://wezfurlong.org/wezterm/config/lua/config/enable_kitty_keyboard.html)
        // * [notcurses library](https://github.com/dankamongmen/notcurses/issues/2131)
        // * [neovim text editor](https://github.com/neovim/neovim/pull/18181)
        // * [kakoune text editor](https://github.com/mawww/kakoune/issues/4103)
        // * [dte text editor](https://gitlab.com/craigbarnes/dte/-/issues/138)
        //
        // Refer to https://sw.kovidgoyal.net/kitty/keyboard-protocol/ if you're curious.
        let _ = execute!(
            stdout(),
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
            )
        );
    }

    let mut stdout = std::io::BufWriter::new(std::io::stderr());

    loop {
        let event = crossterm::event::read()
            .map_err(|err| IoError::new_internal(err, "Could not read event"))?;
        // match Esc with no modifiers, but ignoring KeyEventState (e.g. NumLock/CapsLock)
        if let Event::Key(KeyEvent {
            code: KeyCode::Esc,
            modifiers: crossterm::event::KeyModifiers::NONE,
            kind: crossterm::event::KeyEventKind::Press,
            ..
        }) = event
        {
            break;
        }
        // stdout.queue(crossterm::style::Print(format!("event: {:?}", &event)))?;
        // stdout.queue(crossterm::style::Print("\r\n"))?;

        // Get a record
        let v = print_events_helper(event, span)?;
        // Print out the record
        let o = match v {
            Value::Record { val, .. } => val
                .iter()
                .map(|(x, y)| format!("{}: {}", x, y.to_expanded_string("", config)))
                .collect::<Vec<String>>()
                .join(", "),

            _ => "".to_string(),
        };
        stdout
            .queue(crossterm::style::Print(o))
            .map_err(|err| IoError::new_internal(err, "Could not print output record"))?;
        stdout
            .queue(crossterm::style::Print("\r\n"))
            .map_err(|err| IoError::new_internal(err, "Could not print linebreak"))?;
        stdout
            .flush()
            .map_err(|err| IoError::new_internal(err, "Could not flush"))?;
    }

    if config.use_kitty_protocol {
        let _ = execute!(
            std::io::stdout(),
            crossterm::event::PopKeyboardEnhancementFlags
        );
    }

    terminal::disable_raw_mode()
        .map_err(|err| IoError::new_internal(err, "Could not disable raw mode"))?;

    Ok(Value::nothing(span))
}

// this fn is totally ripped off from crossterm's examples
// it's really a diagnostic routine to see if crossterm is
// even seeing the events. if you press a key and no events
// are printed, it's a good chance your terminal is eating
// those events.
fn print_events_helper(event: Event, span: Span) -> Result<Value, ShellError> {
    if let Event::Key(KeyEvent {
        code,
        modifiers,
        kind,
        state,
    }) = event
    {
        match code {
            KeyCode::Char(c) => {
                let record = record! {
                    "char" => Value::string(format!("{c}"), span),
                    "code" => Value::string(format!("{:#08x}", u32::from(c)), span),
                    "modifier" => Value::string(format!("{modifiers:?}"), span),
                    "flags" => Value::string(format!("{modifiers:#08b}"), span),
                    "kind" => Value::string(format!("{kind:?}"), span),
                    "state" => Value::string(format!("{state:?}"), span),
                };
                Ok(Value::record(record, span))
            }
            _ => {
                let record = record! {
                    "code" => Value::string(format!("{code:?}"), span),
                    "modifier" => Value::string(format!("{modifiers:?}"), span),
                    "flags" => Value::string(format!("{modifiers:#08b}"), span),
                    "kind" => Value::string(format!("{kind:?}"), span),
                    "state" => Value::string(format!("{state:?}"), span),
                };
                Ok(Value::record(record, span))
            }
        }
    } else {
        let record = record! { "event" => Value::string(format!("{event:?}"), span) };
        Ok(Value::record(record, span))
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(KeybindingsListen)
    }
}
