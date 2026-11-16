use super::sysinfo_error;
use nu_engine::command_prelude::*;
use nu_protocol::Effect;
use sysinfo::Components;

#[derive(Clone)]
pub struct SysTemp;

impl Command for SysTemp {
    fn name(&self) -> &str {
        "sys temp"
    }

    fn signature(&self) -> Signature {
        Signature::build("sys temp")
            .effect(Effect::Reads)
            .filter()
            .category(Category::System)
            // `critical` is there for the components that report one.
            .input_output_types(vec![(
                Type::Nothing,
                Type::Table(
                    [
                        ("unit", Type::String),
                        ("temp", Type::Float),
                        ("high", Type::Float),
                    ]
                    .into(),
                ),
            )])
    }

    fn description(&self) -> &str {
        "View the temperatures of system components."
    }

    fn extra_description(&self) -> &str {
        "Some system components do not support temperature readings, so this command may return an empty list if no components support temperature."
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(temp(call.head)?.into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Show the system temperatures",
                example: "sys temp",
                result: None,
            },
            Example {
                description: "Show the unit and value of each sensor",
                example: "sys temp | select unit temp",
                result: None,
            },
            Example {
                description: "Show sensors that also report a high threshold",
                example: "sys temp | where high != null",
                result: None,
            },
        ]
    }
}

fn temp(span: Span) -> Result<Value, ShellError> {
    let components = Components::new_with_refreshed_list()
        .map_err(|err| sysinfo_error(err, span))?
        .iter()
        .map(|component| {
            let mut record = record! {
                "unit" => Value::string(component.label(), span),
                "temp" => Value::float(component.temperature().unwrap_or(f32::NAN).into(), span),
                "high" => Value::float(component.max().unwrap_or(f32::NAN).into(), span),
            };

            if let Some(critical) = component.critical() {
                record.push("critical", Value::float(critical.into(), span));
            }

            Value::record(record, span)
        })
        .collect();

    Ok(Value::list(components, span))
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(SysTemp)
    }
}
