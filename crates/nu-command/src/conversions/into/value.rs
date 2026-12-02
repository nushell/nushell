use nu_engine::command_prelude::*;
use nu_protocol::Effect;

#[derive(Clone)]
pub struct IntoValue;

impl Command for IntoValue {
    fn name(&self) -> &str {
        "into value"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .effect(Effect::Const)
            .description(self.description())
            .extra_description(self.extra_description())
            .input_output_type(Type::Any, Type::Any)
            .category(Category::Conversions)
    }

    fn description(&self) -> &str {
        "Convert custom values into base values."
    }

    fn extra_description(&self) -> &str {
        "Custom values from plugins have a base value representation. \
        This extracts that base value representation. \
        For streams use `collect`."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["custom", "base", "convert", "conversion"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Base values pass through unchanged.",
                example: "42 | into value",
                result: Some(Value::test_int(42)),
            },
            Example {
                description: "Strings are already base values.",
                example: "'hello' | into value",
                result: Some(Value::test_string("hello")),
            },
            Example {
                description: "Lists of base values pass through unchanged.",
                example: "[1 2 3] | into value",
                result: Some(Value::test_list(vec![
                    Value::test_int(1),
                    Value::test_int(2),
                    Value::test_int(3),
                ])),
            },
        ]
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        _call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        if let PipelineData::Value(v @ Value::Custom { .. }, metadata) = input {
            let span = v.span();
            let val = v.into_custom_value()?;
            return Ok(PipelineData::value(val.to_base_value(span)?, metadata));
        }

        Ok(input)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(IntoValue)
    }
}
