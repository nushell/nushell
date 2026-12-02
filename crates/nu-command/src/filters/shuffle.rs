use nu_engine::command_prelude::*;
use nu_protocol::{Effect, Follows};
use rand::{prelude::SliceRandom, rng};

#[derive(Clone)]
pub struct Shuffle;

impl Command for Shuffle {
    fn name(&self) -> &str {
        "shuffle"
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("shuffle")
            .effect(Effect::Const)
            .follows(Follows::Input)
            .input_output_types(vec![(
                Type::List(Box::new(Type::Any)),
                Type::List(Box::new(Type::Any)),
            )])
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Shuffle rows randomly."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let metadata = input.take_metadata();
        let mut values = input.into_iter_strict(call.head)?.collect_values()?;
        values.shuffle(&mut rng());
        let iter = values.into_iter();
        Ok(iter.into_pipeline_data_with_metadata(
            call.head,
            engine_state.signals().clone(),
            metadata,
        ))
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Shuffle rows randomly (execute it several times and see the difference).",
                example: "[[version patch]; ['1.0.0' false] ['3.0.1' true] ['2.0.0' false]] | shuffle",
                result: None,
            },
            Example {
                description: "Randomly pick one item from a list.",
                example: "['rock' 'paper' 'scissors'] | shuffle | first | describe",
                result: Some(Value::test_string("string")),
            },
            Example {
                description: "Shuffle a table, then sort it back into a known order.",
                example: "[[n]; [3] [1] [2]] | shuffle | sort-by n | get n",
                result: Some(Value::test_list(vec![
                    Value::test_int(1),
                    Value::test_int(2),
                    Value::test_int(3),
                ])),
            },
        ]
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Shuffle)
    }
}
