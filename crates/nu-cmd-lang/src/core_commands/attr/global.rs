use nu_engine::command_prelude::*;

#[derive(Clone)]
pub struct AttrGlobal;

impl Command for AttrGlobal {
    fn name(&self) -> &str {
        "attr global"
    }

    fn signature(&self) -> Signature {
        Signature::build("attr global")
            .input_output_type(
                Type::Nothing,
                Type::one_of([Type::Bool, Type::list(Type::String)]),
            )
            .optional(
                "flags",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "The flags that inherit to subcommands; omit to mark every flag global.",
            )
            .category(Category::Core)
    }

    fn description(&self) -> &str {
        "Attribute letting an extern's options also follow the words of its subcommands."
    }

    fn extra_description(&self) -> &str {
        "With `@global [-n --context]` (or bare `@global` for every option) on `extern kubectl [--namespace(-n): string, --context: string]`, `kubectl get -n kube-system` reads `-n` as kubectl's, as kubectl, jj and nix do. A subcommand's own option of the same spelling shadows it."
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let value = call
            .opt::<Value>(engine_state, stack, 0)?
            .unwrap_or_else(|| Value::bool(true, call.head));
        Ok(value.into_pipeline_data())
    }

    fn run_const(
        &self,
        _working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let value = call
            .opt_const::<Value>(stack, 0)?
            .unwrap_or_else(|| Value::bool(true, call.head));
        Ok(value.into_pipeline_data())
    }

    fn is_const(&self) -> bool {
        true
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Let `--namespace` and `--context` follow `kubectl` subcommands.",
                example: "@global [-n --context]\nextern kubectl [--namespace(-n): string, --context: string]\nextern \"kubectl get\" [resource?: string]",
                result: None,
            },
            Example {
                description: "Mark every flag of `kubectl` global.",
                example: "@global\nextern kubectl [--namespace(-n): string]\nextern \"kubectl get\" [resource?: string]",
                result: None,
            },
        ]
    }
}
