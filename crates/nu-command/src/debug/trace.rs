use super::util::run_with_debugger;
use nu_engine::{ClosureEvalOnce, command_prelude::*};
use nu_protocol::{ByteStreamSource, PipelineExecutionData, debugger::Tracer, engine::Closure};

#[derive(Clone)]
pub struct DebugTrace;

impl Command for DebugTrace {
    fn name(&self) -> &str {
        "debug trace"
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("debug trace")
            .required("closure", SyntaxShape::Closure(None), "The closure to run.")
            .input_output_types(vec![(Type::Any, Type::Any)])
            .category(Category::Debug)
    }

    fn description(&self) -> &str {
        "Run a closure and print each of its statements to stderr before it runs."
    }

    fn extra_description(&self) -> &str {
        "This shows what a script is doing while it runs, for example to find out where it fails or
hangs. If the arguments of an external command contain variables or subexpressions, the command is
also printed with their values. To trace a script, use `debug trace { source script.nu }` with
the path to your script.

The commands and closures that the closure calls are traced too, but not the standard library. The
result of the closure is returned. A stream is collected first, because its closures only run when
it's read, so an endless stream such as `open --follow` doesn't return. The content of other files
and the output of an external command still stream."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["xtrace", "verbose", "log"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        self.run_with_exit_status(engine_state, stack, call, input)
            .map(|p| p.body)
    }

    fn run_with_exit_status(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineExecutionData, ShellError> {
        let closure: Closure = call.req(engine_state, stack, 0)?;

        let tracer = Box::new(Tracer::default());
        let (data, _) = run_with_debugger(engine_state, tracer, call.head, || {
            let mut data = ClosureEvalOnce::try_new_preserve_out_dest(
                engine_state,
                stack,
                closure,
                call.head,
            )?
            .run_with_input_and_exit_status(input)?;
            data.body = match data.body {
                PipelineData::ListStream(stream, metadata) => {
                    PipelineData::value(stream.into_value()?, metadata)
                }
                // `to text` and `str join` turn a list stream into bytes, closures and all, so this
                // collects such a stream. `open --follow` looks the same. Other files and the output
                // of external commands still stream.
                PipelineData::ByteStream(stream, metadata)
                    if matches!(stream.source(), ByteStreamSource::Read(_)) =>
                {
                    PipelineData::value(stream.into_value()?, metadata)
                }
                body => body,
            };
            Ok(data)
        })?;
        Ok(data)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Trace a call to a custom command.",
                example: "debug trace { def double [n: int] { $n * 2 }; double 21 }",
                result: Some(Value::test_int(42)),
            },
            Example {
                description: "Print the statements of a closure and use its result.",
                example: "debug trace { let x = 2; $x * 3 }",
                result: Some(Value::test_int(6)),
            },
        ]
    }
}
