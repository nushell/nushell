use nu_engine::command_prelude::*;
use nu_protocol::OutDest;
use std::io::{self, Write};

/// Keep an unfinished line so concurrent prints write it and its newline together.
struct LineWriter<W> {
    out: W,
    unfinished: Vec<u8>,
}

impl<W: Write> Write for LineWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        const LIMIT: usize = 8192;
        let chunk = &buf[..buf.len().min(LIMIT)];
        self.unfinished.extend_from_slice(chunk);
        let end = match chunk.iter().rposition(|&byte| byte == b'\n') {
            Some(i) => self.unfinished.len() - chunk.len() + i + 1,
            // Stream long lines, keeping one byte to mark an unfinished line.
            None if self.unfinished.len() > LIMIT => self.unfinished.len() - 1,
            None => return Ok(chunk.len()),
        };
        let result = self.out.write_all(&self.unfinished[..end]);
        self.unfinished.drain(..end);
        result.map(|()| chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

#[derive(Clone)]
pub struct Print;

impl Command for Print {
    fn name(&self) -> &str {
        "print"
    }

    fn signature(&self) -> Signature {
        Signature::build("print")
            .input_output_types(vec![
                (Type::Nothing, Type::Nothing),
                (Type::Any, Type::Nothing),
            ])
            .allow_variants_without_examples(true)
            .rest("rest", SyntaxShape::Any, "The values to print.")
            .switch(
                "no-newline",
                "Print without inserting a newline for the line ending.",
                Some('n'),
            )
            .switch("stderr", "Print to stderr instead of stdout.", Some('e'))
            .switch(
                "raw",
                "Print without formatting (including binary data).",
                Some('r'),
            )
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Print the given values to stdout."
    }

    fn extra_description(&self) -> &str {
        r#"Unlike `echo`, this command does not return any value (`print | describe` will return "nothing").
Since this command has no output, there is no point in piping it with other commands.

`print` may be used inside blocks of code (e.g.: hooks) to display text during execution without interfering with the pipeline.
To display a value while passing it along the pipeline, use `inspect` instead.
In protocol modes (`--lsp`, `--mcp`), `print` always writes to stderr to keep stdout reserved for protocol messages."#
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["display"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let args: Vec<Value> = call.rest(engine_state, stack, 0)?;
        let no_newline = call.has_flag(engine_state, stack, "no-newline")?;
        let raw = call.has_flag(engine_state, stack, "raw")?;

        // In protocol modes (LSP, MCP, DAP), reserve stdout for protocol messages.
        let to_stderr = if engine_state.is_lsp || engine_state.is_mcp || engine_state.is_dap {
            true
        } else {
            call.has_flag(engine_state, stack, "stderr")?
        };

        // This will allow for easy printing of pipelines as well
        if !args.is_empty() {
            for arg in args {
                if raw {
                    arg.into_pipeline_data()
                        .print_raw(engine_state, no_newline, to_stderr)?;
                } else {
                    arg.into_pipeline_data().print_table(
                        engine_state,
                        stack,
                        no_newline,
                        to_stderr,
                    )?;
                }
            }
        } else if !input.is_nothing() {
            match input {
                PipelineData::ByteStream(stream, _)
                    if !no_newline && stream.type_() == ByteStreamType::String =>
                {
                    let span = stream.span();
                    let out: Box<dyn Write> = if to_stderr {
                        Box::new(engine_state.job_output_writer(io::stderr()))
                    } else {
                        Box::new(engine_state.job_output_writer(io::stdout()))
                    };
                    let mut writer = LineWriter {
                        out,
                        unfinished: Vec::new(),
                    };
                    // Finish any partial output even if waiting for the child failed.
                    let result = stream.write_to(&mut writer);
                    if !writer.unfinished.is_empty() {
                        writer
                            .write_all(b"\n")
                            .and_then(|()| writer.flush())
                            .map_err(|err| IoError::new(err, span, None))?;
                    }
                    result?;
                }
                input if raw => input.print_raw(engine_state, no_newline, to_stderr)?,
                input => input.print_table(engine_state, stack, no_newline, to_stderr)?,
            }
        }

        Ok(PipelineData::empty())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Print 'hello world'",
                example: r#"print "hello world""#,
                result: None,
            },
            Example {
                description: "Print the sum of 2 and 3",
                example: "print (2 + 3)",
                result: None,
            },
            Example {
                description: "Print 'ABC' from binary data",
                example: "0x[41 42 43] | print --raw",
                result: None,
            },
        ]
    }

    // Output piped into `print` looks the same as at the terminal, so an extern with
    // `@structured` runs as written here too.
    fn pipe_redirection(&self) -> (Option<OutDest>, Option<OutDest>) {
        (Some(OutDest::PipeRaw), None)
    }
}
