use nu_engine::command_prelude::*;
use nu_protocol::engine::CommandType;

#[derive(Clone)]
pub struct Continue;

impl Command for Continue {
    fn name(&self) -> &str {
        "continue"
    }

    fn description(&self) -> &str {
        "Continue a loop from the next iteration."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("continue")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .category(Category::Core)
    }

    fn extra_description(&self) -> &str {
        "This command is a parser keyword. For details, check:
  https://www.nushell.sh/book/thinking_in_nu.html

  continue can only be used in while, loop, and for loops. It can not be used with each or other filter commands"
    }

    fn command_type(&self) -> CommandType {
        CommandType::Keyword
    }
    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Err(super::indirect_keyword_call(self.name(), call.head))
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example::with_result(
                "Continue a loop from the next iteration.",
                "for i in 1..10 { if $i == 5 { continue }; print $i }",
                (),
            ),
            Example::with_result(
                "Skip the odd numbers and sum the even ones.",
                "mut total = 0; for i in 1..10 { if $i mod 2 == 1 { continue }; $total += $i }; $total",
                30,
            ),
            Example::with_result(
                "Skip an item in a `while` loop.",
                "mut n = 0; while $n < 5 { $n += 1; if $n == 3 { continue } }; $n",
                5,
            ),
        ]
    }
}
