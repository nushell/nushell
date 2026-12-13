use nu_engine::command_prelude::*;
use rand::{prelude::SliceRandom, rng};

#[derive(Clone)]
pub struct Shuffle;

impl Command for Shuffle {
    fn name(&self) -> &str {
        "shuffle"
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("shuffle")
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
            Example::plain(
                "Shuffle rows randomly (execute it several times and see the difference).",
                "[[version patch]; ['1.0.0' false] ['3.0.1' true] ['2.0.0' false]] | shuffle",
            ),
            Example::with_result(
                "Randomly pick one item from a list.",
                "['rock' 'paper' 'scissors'] | shuffle | first | describe",
                "string",
            ),
            Example::with_result(
                "Shuffle a table, then sort it back into a known order.",
                "[[n]; [3] [1] [2]] | shuffle | sort-by n | get n",
                [1, 2, 3],
            ),
        ]
    }
}
