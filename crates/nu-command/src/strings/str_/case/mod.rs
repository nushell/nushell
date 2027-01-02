mod capitalize;
mod downcase;
mod str_;
mod upcase;

pub use capitalize::StrCapitalize;
pub use downcase::StrDowncase;
pub use downcase::StrLowercase;
pub use str_::Str;
pub use upcase::StrUpcase;
pub use upcase::StrUppercase;

use nu_cmd_base::input_handler::{CellPathOnlyArgs, operate as general_operate};
use nu_engine::command_prelude::*;
use nu_protocol::Signals;

pub fn operate(
    call: &Call,
    input: PipelineData,
    cell_paths: Vec<CellPath>,
    signals: &Signals,
    case_operation: fn(&str) -> String,
) -> Result<PipelineData, ShellError> {
    general_operate(
        move |v, _, head| action(v, case_operation, head),
        CellPathOnlyArgs::from(cell_paths),
        input,
        call.head,
        signals,
    )
}

fn action(input: &Value, case_operation: fn(&str) -> String, head: Span) -> Value {
    match input {
        Value::String { val, .. } => Value::string(case_operation(val), head),
        Value::Error { .. } => input.clone(),
        _ => Value::error(
            ShellError::OnlySupportsThisInputType {
                exp_input_type: "string".into(),
                wrong_type: input.get_type().to_string(),
                dst_span: head,
                src_span: input.span(),
            },
            head,
        ),
    }
}
