use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct MathCosH;

impl Command for MathCosH {
    fn name(&self) -> &str {
        "math cosh"
    }

    fn signature(&self) -> Signature {
        Signature::build("math cosh")
            .input_output_types(vec![
                (Type::Number, Type::Float),
                (Type::Range, Type::List(Box::new(Type::Float))),
                (
                    Type::List(Box::new(Type::Number)),
                    Type::List(Box::new(Type::Float)),
                ),
            ])
            .allow_variants_without_examples(true)
            .category(Category::Math)
    }

    fn description(&self) -> &str {
        "Returns the hyperbolic cosine of the number."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["trigonometry", "hyperbolic"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        // This doesn't match explicit nulls
        if let PipelineData::Empty = input {
            return Err(ShellError::PipelineEmpty { dst_span: head });
        }
        super::ensure_bounded_range(&input, head)?;
        input.map(move |value| operate(value, head), engine_state.signals())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        let e = std::f64::consts::E;
        vec![
            Example {
                description: "Apply the hyperbolic cosine to 1",
                example: "1 | math cosh",
                result: Some(Value::test_float(((e * e) + 1.0) / (2.0 * e))),
            },
            Example {
                description: "Apply the hyperbolic cosine to a list of values",
                example: "[0 1 2] | math cosh | math round --precision 4",
                result: Some(Value::test_list(vec![
                    Value::test_float(1.0),
                    Value::test_float(1.5431),
                    Value::test_float(3.7622),
                ])),
            },
            Example {
                description: "The hyperbolic cosine is symmetric around zero",
                example: "[-1 1] | math cosh | math round --precision 4",
                result: Some(Value::test_list(vec![
                    Value::test_float(1.5431),
                    Value::test_float(1.5431),
                ])),
            },
        ]
    }
}

fn operate(value: Value, head: Span) -> Value {
    match value {
        numeric @ (Value::Int { .. } | Value::Float { .. }) => {
            let span = numeric.span();

            let (val, span) = match numeric {
                Value::Int { val, .. } => (val as f64, span),
                Value::Float { val, .. } => (val, span),
                _ => unreachable!(),
            };

            Value::float(val.cosh(), span)
        }
        Value::Error { .. } => value,
        other => Value::error(
            ShellError::OnlySupportsThisInputType {
                exp_input_type: "numeric".into(),
                wrong_type: other.get_type().to_string(),
                dst_span: head,
                src_span: other.span(),
            },
            head,
        ),
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(MathCosH)
    }
}
