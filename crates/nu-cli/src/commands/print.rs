use nu_engine::command_prelude::*;
use nu_protocol::OutDest;
use std::io::{self, Write};

/// Keep foreground lines together, but show job progress as it arrives.
struct LineWriter<W> {
    out: W,
    live: bool,
    unfinished: Vec<u8>,
    needs_newline: bool,
}

impl<W: Write> LineWriter<W> {
    fn new(out: W, live: bool) -> Self {
        Self {
            out,
            live,
            unfinished: Vec::new(),
            needs_newline: false,
        }
    }

    fn finish(&mut self) -> io::Result<()> {
        if self.needs_newline {
            self.write_all(b"\n")?;
            self.flush()?;
        }
        Ok(())
    }
}

impl<W: Write> Write for LineWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        const LIMIT: usize = 8192;
        let chunk = &buf[..buf.len().min(LIMIT)];
        if self.live {
            self.out.write_all(chunk)?;
            self.needs_newline = !chunk.ends_with(b"\n");
            return Ok(chunk.len());
        }

        self.needs_newline = !chunk.ends_with(b"\n");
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
                    let mut writer =
                        LineWriter::new(out, engine_state.routes_output_to_job_output());
                    // Finish any partial output even if waiting for the child failed.
                    let result = stream.write_to(&mut writer);
                    writer
                        .finish()
                        .map_err(|err| IoError::new(err, span, None))?;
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
                description: "Print a greeting from a script.",
                example: r#"print "hello world""#,
                result: None,
            },
            Example {
                description: "Print a table without adding it to the pipeline.",
                example: "[[name score]; [Ada 92] [Grace 97]] | print",
                result: None,
            },
            Example {
                description: "Print raw bytes instead of their number formatting.",
                example: "0x[41 42 43] | print --raw",
                result: None,
            },
            Example {
                description: "Show progress on one line, without a trailing newline.",
                example: r#"print --no-newline "loading...""#,
                result: None,
            },
            Example {
                description: "Write a warning to stderr so stdout stays clean.",
                example: r#"print --stderr "something went wrong""#,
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

#[cfg(test)]
mod tests {
    use super::{LineWriter, Write};

    #[test]
    fn line_writer_ends_unfinished_lines_once() {
        for live in [false, true] {
            let mut writer = LineWriter::new(Vec::new(), live);
            writer.write_all(b"a").unwrap();
            // A job shows a partial line at once; the foreground holds it until its newline.
            let shown: &[u8] = if live { b"a" } else { b"" };
            assert_eq!(writer.out, shown);
            writer.finish().unwrap();
            assert_eq!(writer.out, b"a\n");

            // An empty stream, an empty write and a finished line get no newline.
            let mut writer = LineWriter::new(Vec::new(), live);
            writer.finish().unwrap();
            assert!(writer.out.is_empty());
            writer.write_all(b"a\n").unwrap();
            assert_eq!(writer.write(b"").unwrap(), 0);
            writer.finish().unwrap();
            assert_eq!(writer.out, b"a\n");
        }
    }
}
