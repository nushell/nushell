use nu_cmd_base::input_handler::{CellPathOnlyArgs, operate};
use nu_engine::command_prelude::*;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone)]
pub struct StrNormalize;

impl Command for StrNormalize {
    fn name(&self) -> &str {
        "str normalize"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![
                (Type::String, Type::String),
                (Type::list(Type::String), Type::list(Type::String)),
                (Type::table(), Type::table()),
                (Type::record(), Type::record()),
            ])
            .allow_variants_without_examples(true)
            .required(
                "form",
                SyntaxShape::String,
                "Unicode normalization form: NFC (compose) or NFD (decompose).",
            )
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "For a data structure input, normalize strings at the given cell paths.",
            )
            .category(Category::Strings)
    }

    fn description(&self) -> &str {
        "Normalize Unicode text to its composed or decomposed form."
    }

    fn extra_description(&self) -> &str {
        "NFD keeps combining marks. Removing them can change the meaning of text and does not guarantee ASCII output."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["nfc", "nfd", "accents", "diacritics"]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        normalize(
            engine_state,
            call.head,
            input,
            call.req(engine_state, stack, 0)?,
            call.rest(engine_state, stack, 1)?,
        )
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        normalize(
            working_set.permanent(),
            call.head,
            input,
            call.req_const(stack, 0)?,
            call.rest_const(stack, 1)?,
        )
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Compose a letter and a combining acute accent.",
                example: r#""a\u{0301}" | str normalize nfc"#,
                result: Some(Value::test_string("á")),
            },
            Example {
                description: "Decompose a letter into its base and combining accent.",
                example: "'á' | str normalize nfd",
                result: Some(Value::test_string("a\u{0301}")),
            },
            Example {
                description: "Remove combining marks from a name after decomposition.",
                example: r#"'José.García' | str normalize nfd | str replace --all --regex '\p{M}' ''"#,
                result: Some(Value::test_string("Jose.Garcia")),
            },
        ]
    }
}

fn normalize(
    engine_state: &EngineState,
    head: Span,
    input: PipelineData,
    form: Spanned<String>,
    paths: Vec<CellPath>,
) -> Result<PipelineData, ShellError> {
    let normalize: fn(&str) -> String = match form.item.to_ascii_lowercase().as_str() {
        "nfc" => |s| s.nfc().collect(),
        "nfd" => |s| s.nfd().collect(),
        _ => {
            return Err(ShellError::InvalidValue {
                valid: "NFC or NFD".into(),
                actual: form.item,
                span: form.span,
            });
        }
    };

    operate(
        move |value, _, span| match value {
            Value::String { val, .. } => Value::string(normalize(val), span),
            _ => Value::error(
                ShellError::OnlySupportsThisInputType {
                    exp_input_type: "string".into(),
                    wrong_type: value.get_type().to_string(),
                    dst_span: span,
                    src_span: value.span(),
                },
                span,
            ),
        },
        CellPathOnlyArgs::from(paths),
        input,
        head,
        engine_state.signals(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrNormalize)
    }
}
