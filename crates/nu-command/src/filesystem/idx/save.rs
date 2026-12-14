use super::state::save_runtime;
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct IdxSave;

impl Command for IdxSave {
    fn name(&self) -> &str {
        "idx save"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .required(
                "file",
                SyntaxShape::Filepath,
                "Path of the index file to write.",
            )
            .input_output_types(vec![(Type::Nothing, Type::record())])
            .category(Category::FileSystem)
    }

    fn description(&self) -> &str {
        "Save the current idx index to a file."
    }

    fn extra_description(&self) -> &str {
        "`idx load` reads the file back without scanning the directory, for example in a later `nu` process. \
The file holds relative paths, sizes and modification times. It holds no file contents and not the indexed directory, so `idx load` asks for the directory again. \
Saving is refused while the initial scan is running. If the watcher added files or directories after the scan, `idx save` rescans the directory first so the file includes them. \
It waits up to 300 s for the rescan, and Ctrl-C stops the wait. If new files keep appearing through 3 rescans, the save gives up. A save that times out, is stopped or gives up writes no file. \
The file is written next to its destination and renamed into place, so readers never see a partly written file. \
Save it outside the indexed directory: otherwise the index lists its own file, and the next save rescans because the watcher saw it appear."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![Example {
            description: "Index a directory and save the index next to it.",
            example: "idx init project --wait; idx save project-index.fff",
            result: None,
        }]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let file: Spanned<String> = call.req(engine_state, stack, 0)?;
        let cwd = engine_state.cwd(Some(stack))?;
        let abs = nu_path::expand_path_with(file.item, cwd, true);
        let file = Spanned {
            item: abs.as_path(),
            span: file.span,
        };
        Ok(PipelineData::value(
            save_runtime(file, engine_state.signals(), call.head)?,
            None,
        ))
    }
}
