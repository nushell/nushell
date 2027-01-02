use super::byte_stream::{RandomDistribution, random_byte_stream};
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct RandomBinary;

impl Command for RandomBinary {
    fn name(&self) -> &str {
        "random binary"
    }

    fn signature(&self) -> Signature {
        Signature::build("random binary")
            .input_output_types(vec![(Type::Nothing, Type::Binary)])
            .allow_variants_without_examples(true)
            .required(
                "length",
                SyntaxShape::OneOf(vec![SyntaxShape::Int, SyntaxShape::Filesize]),
                "Length of the output binary.",
            )
            .named(
                "seed",
                SyntaxShape::Int,
                "Seeds the RNG to get reproducible results.",
                None,
            )
            .category(Category::Random)
    }

    fn description(&self) -> &str {
        "Generate random bytes."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["generate", "bytes"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let length_val = call.req(engine_state, stack, 0)?;
        let length = match length_val {
            Value::Int { val, .. } => usize::try_from(val).map_err(|_| ShellError::InvalidValue {
                valid: "a non-negative int or filesize".into(),
                actual: val.to_string(),
                span: length_val.span(),
            }),
            Value::Filesize { val, .. } => {
                usize::try_from(val).map_err(|_| ShellError::InvalidValue {
                    valid: "a non-negative int or filesize".into(),
                    actual: stack
                        .get_config(engine_state)
                        .filesize
                        .format(val)
                        .to_string(),
                    span: length_val.span(),
                })
            }
            val => Err(ShellError::RuntimeTypeMismatch {
                expected: Type::custom("int or filesize"),
                actual: val.get_type(),
                span: val.span(),
            }),
        }?;
        let seed: Option<i64> = call.get_flag(engine_state, stack, "seed")?;

        Ok(random_byte_stream(
            RandomDistribution::Binary,
            length,
            seed,
            call.head,
            engine_state.signals().clone(),
        ))
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Generate 16 random bytes.",
                example: "random binary 16",
                result: None,
            },
            Example {
                description: "Generate 1 random kilobyte.",
                example: "random binary 1kb",
                result: None,
            },
            Example {
                description: "Generate 4 reproducible random bytes with a seed.",
                example: "random binary --seed 42 4",
                result: Some(Value::test_binary(vec![0xa1, 0x5b, 0x5d, 0x39])),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(RandomBinary)
    }
}
