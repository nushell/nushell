use nu_engine::command_prelude::*;
use nu_protocol::OutDest;
use std::io::{self, Read};

/// Supply a missing newline at EOF, including for an empty string stream.
struct NewlineReader<R> {
    inner: Option<R>,
    ends_in_newline: bool,
}

impl<R: Read> Read for NewlineReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = match &mut self.inner {
            Some(reader) => reader.read(buf)?,
            None => 0,
        };
        if n > 0 {
            self.ends_in_newline = buf[n - 1] == b'\n';
            return Ok(n);
        }

        // Reading a terminal again after EOF can block until another Ctrl+D.
        self.inner = None;
        if !self.ends_in_newline {
            self.ends_in_newline = true;
            buf[0] = b'\n';
            return Ok(1);
        }
        Ok(0)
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
            let input = match input {
                PipelineData::ByteStream(stream, metadata)
                    if !no_newline && stream.type_() == ByteStreamType::String =>
                {
                    let span = stream.span();
                    let signals = stream.signals().clone();
                    let reader = NewlineReader {
                        inner: stream.reader(),
                        ends_in_newline: false,
                    };
                    PipelineData::ByteStream(
                        ByteStream::read(reader, span, signals, ByteStreamType::String),
                        metadata,
                    )
                }
                input => input,
            };
            if raw {
                input.print_raw(engine_state, no_newline, to_stderr)?;
            } else {
                input.print_table(engine_state, stack, no_newline, to_stderr)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newline_reader_stops_at_first_eof() -> io::Result<()> {
        struct SingleEof(Option<&'static [u8]>);

        impl Read for SingleEof {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let Some(mut bytes) = self.0.take() else {
                    return Err(io::Error::other("read after EOF"));
                };
                let n = bytes.read(buf)?;
                if n > 0 || buf.is_empty() {
                    self.0 = Some(bytes);
                }
                Ok(n)
            }
        }

        for input in [b"x".as_slice(), b"x\n", b""] {
            let mut reader = NewlineReader {
                inner: Some(SingleEof(Some(input))),
                ends_in_newline: false,
            };
            assert_eq!(reader.read(&mut [])?, 0);
            let mut output = Vec::new();
            reader.read_to_end(&mut output)?;
            assert_eq!(output, if input.is_empty() { &b"\n"[..] } else { b"x\n" });
            assert_eq!(reader.read(&mut [0])?, 0);
        }
        Ok(())
    }
}
