use super::state::load_runtime;
use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct IdxLoad;

impl Command for IdxLoad {
    fn name(&self) -> &str {
        "idx load"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .required(
                "file",
                SyntaxShape::Filepath,
                "Index file written by `idx save`.",
            )
            .required(
                "path",
                SyntaxShape::Directory,
                "Directory the index was saved from.",
            )
            .input_output_types(vec![(Type::Nothing, Type::record())])
            .category(Category::FileSystem)
    }

    fn description(&self) -> &str {
        "Load an index saved by `idx save` without scanning the directory."
    }

    fn extra_description(&self) -> &str {
        "The loaded index replaces the current one. It does not watch the filesystem and has no content index, so `idx search` reads each file from disk. \
Files created, deleted or renamed after the save don't show up until `idx init` scans the directory again. \
Symlinked files saved by `idx init --follow-symlinks` stay listed, but `idx search` skips them. \
Index files are tied to the version of the indexing library that nushell was built with. After an upgrade, `idx load` reports an older file as obsolete; run `idx init` and `idx save` again."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![Example {
            description: "Load a saved index for the `project` directory.",
            example: "idx load project-index.fff project",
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
        let path: Spanned<String> = call.req(engine_state, stack, 1)?;
        let cwd = engine_state.cwd(Some(stack))?;
        let file_abs = nu_path::expand_path_with(file.item, &cwd, true);
        let path_abs = nu_path::expand_path_with(path.item, &cwd, true);
        let status = load_runtime(
            Spanned {
                item: file_abs.as_path(),
                span: file.span,
            },
            Spanned {
                item: path_abs.as_path(),
                span: path.span,
            },
            call.head,
        )?;
        Ok(PipelineData::value(status.to_value(call.head), None))
    }
}
