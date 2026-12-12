use crossterm::{
    QueueableCommand,
    cursor::MoveTo,
    terminal::{Clear as ClearCommand, ClearType},
};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::{generic::GenericError, io::IoError};

use std::io::Write;

#[derive(Clone)]
pub struct Clear;

impl Command for Clear {
    fn name(&self) -> &str {
        "clear"
    }

    fn description(&self) -> &str {
        "Clear the terminal screen."
    }

    fn extra_description(&self) -> &str {
        "By default clears the current screen and the off-screen scrollback buffer."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["cls"]
    }

    fn signature(&self) -> Signature {
        Signature::build("clear")
            .category(Category::Platform)
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .switch(
                "keep-scrollback",
                "Do not clear the scrollback history.",
                Some('k'),
            )
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        if stack.suppress_stdin {
            return Err(ShellError::Generic(
                GenericError::new(
                    "Cannot clear the terminal in this context",
                    "this command controls the terminal",
                    call.head,
                )
                .with_help(
                    "this stack is detached from the terminal (completion worker, hint closure, \
                     or MCP), so `clear` cannot run here",
                ),
            ));
        }

        let from_io_error = IoError::factory(call.head, None);
        match call.has_flag(engine_state, stack, "keep-scrollback")? {
            true => {
                std::io::stdout()
                    .queue(MoveTo(0, 0))
                    .map_err(&from_io_error)?
                    .queue(ClearCommand(ClearType::All))
                    .map_err(&from_io_error)?
                    .flush()
                    .map_err(&from_io_error)?;
            }
            _ => {
                std::io::stdout()
                    .queue(MoveTo(0, 0))
                    .map_err(&from_io_error)?
                    .queue(ClearCommand(ClearType::All))
                    .map_err(&from_io_error)?
                    .queue(ClearCommand(ClearType::Purge))
                    .map_err(&from_io_error)?
                    .flush()
                    .map_err(&from_io_error)?;
            }
        };

        Ok(PipelineData::empty())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Clear the terminal.",
                example: "clear",
                result: None,
            },
            Example {
                description: "Clear the terminal but not its scrollback history.",
                example: "clear --keep-scrollback",
                result: None,
            },
            Example::plain(
                "Clear the terminal and then continue with another command.",
                "clear; print 'cleared'",
            ),
        ]
    }
}
