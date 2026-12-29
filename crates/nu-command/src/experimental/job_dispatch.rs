use std::{process::Stdio, thread};

use crate::system::{PreparedCommand, prepare_external_command, start_error};
use nu_engine::command_prelude::*;
use nu_protocol::OutDest;

#[derive(Clone)]
pub struct JobDispatch;

impl Command for JobDispatch {
    fn name(&self) -> &str {
        "job dispatch"
    }

    fn description(&self) -> &str {
        "Start an external command that keeps running after Nushell exits."
    }

    fn extra_description(&self) -> &str {
        "The command runs on its own, without a terminal. It isn't in the job list, and neither `exit` nor
closing the terminal ends it. Nushell doesn't wait for it, so a failure after the start isn't reported.

The process ID is returned, for example to end the command with `kill`. On Windows, a command without a
window only ends with `kill --force`.

The command gets no input. Its output is discarded, unless it is redirected to a file with `o>`, `e>`
or `o+e>`. With `o>` or `o+e>`, no process ID is returned."
    }

    fn signature(&self) -> Signature {
        Signature::build("job dispatch")
            .category(Category::Experimental)
            .input_output_types(vec![(
                Type::Nothing,
                Type::one_of([Type::Int, Type::Nothing]),
            )])
            .rest(
                "command",
                SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::Any]),
                "External command to run, with arguments.",
            )
            .allows_unknown_args()
    }

    fn search_terms(&self) -> Vec<&str> {
        vec![
            "background",
            "bg",
            "&",
            "detach",
            "disown",
            "nohup",
            "setsid",
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let rest = call.rest::<Value>(engine_state, stack, 0)?;
        let PreparedCommand {
            mut command,
            executable,
            name,
            cwd,
        } = prepare_external_command(engine_state, stack, head, rest)?;

        // Anything but a file ends with the shell, or belongs to its terminal.
        let output = |dest: &OutDest| match dest {
            OutDest::File(_) => Stdio::try_from(dest).map_err(|err| IoError::new(err, head, None)),
            _ => Ok(Stdio::null()),
        };
        let to_file = matches!(stack.stdout(), OutDest::File(_));
        command
            .stdin(Stdio::null())
            .stdout(output(stack.stdout())?)
            .stderr(output(stack.stderr())?);

        let mut child = nu_system::spawn_detached(&mut command)
            .map_err(|err| start_error(err, &name, &executable, &cwd, head))?;
        let pid = child.id();

        // Nushell stays the parent while it runs, and an ended process stays in the process list
        // until its parent waits for it.
        let _ = thread::Builder::new()
            .name(format!("wait for {pid}"))
            .spawn(move || child.wait());

        // The process ID would end up in the file as well.
        if to_file {
            Ok(PipelineData::empty())
        } else {
            Ok(Value::int(pid.into(), head).into_pipeline_data())
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "job dispatch firefox --new-window https://www.nushell.sh",
                description: "Start a program that stays open when the terminal is closed.",
                result: None,
            },
            Example {
                example: "job dispatch python3 -m http.server o+e> server.log",
                description: "Start a server that writes its output to a file.",
                result: None,
            },
            Example {
                example: "let pid = job dispatch sleep 3600; kill $pid",
                description: "Start a command and end it later.",
                result: None,
            },
        ]
    }
}
