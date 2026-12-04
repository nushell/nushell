use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct ViewFiles;

impl Command for ViewFiles {
    fn name(&self) -> &str {
        "view files"
    }

    fn description(&self) -> &str {
        "View the files registered in nushell's EngineState memory."
    }

    fn extra_description(&self) -> &str {
        "These are files parsed and loaded at runtime."
    }

    fn signature(&self) -> nu_protocol::Signature {
        Signature::build("view files")
            .input_output_types(vec![(
                Type::Nothing,
                Type::Table(
                    vec![
                        ("filename".into(), Type::String),
                        ("start".into(), Type::Int),
                        ("end".into(), Type::Int),
                        ("size".into(), Type::Int),
                    ]
                    .into(),
                ),
            )])
            .category(Category::Debug)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let mut records = vec![];

        // A file can be registered under two spellings of the same path: `use mymod/mod.nu`
        // records the path as written, while `use mymod` records it with forward slashes. Both
        // entries hold the same content, so the view shows the file once, under the spelling
        // that was registered first.
        let mut seen: Vec<String> = Vec::new();

        for file in engine_state.files() {
            let identity = file_identity(&file.name);

            if seen.iter().any(|spelling| *spelling == identity) {
                continue;
            }

            seen.push(identity);

            let start = file.covered_span.start;
            let end = file.covered_span.end;
            records.push(Value::record(
                record! {
                    "filename" => Value::string(&*file.name, call.head),
                    "start" => Value::int(start as i64, call.head),
                    "end" => Value::int(end as i64, call.head),
                    "size" => Value::int(end as i64 - start as i64, call.head),
                },
                call.head,
            ));
        }

        Ok(Value::list(records, call.head).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "View the files registered in Nushell's EngineState memory.",
                example: "view files",
                result: None,
            },
            Example {
                description: "View how Nushell was originally invoked.",
                example: "view files | get 0",
                result: None,
            },
        ]
    }
}

/// The identity of a file name for the view: one path spelled two ways must map to one value.
/// Windows compares paths without regard to case and accepts either separator, so a backslash
/// and a forward-slash spelling of one file collapse; elsewhere the name is taken as written,
/// where a backslash is an ordinary character rather than a separator.
#[cfg(windows)]
fn file_identity(name: &str) -> String {
    name.replace('\\', "/").to_lowercase()
}

#[cfg(not(windows))]
fn file_identity(name: &str) -> String {
    name.to_owned()
}
