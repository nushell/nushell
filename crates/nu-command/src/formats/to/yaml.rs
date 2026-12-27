use nu_engine::command_prelude::*;
use nu_heavy_utils::yaml::{NonRoundtrip, SerializeOptions};

#[derive(Clone)]
pub struct ToYamlLike(&'static str);
pub const TO_YAML: ToYamlLike = ToYamlLike("to yaml");
pub const TO_YML: ToYamlLike = ToYamlLike("to yml");

impl Command for ToYamlLike {
    fn name(&self) -> &str {
        self.0
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![(Type::Any, Type::String)])
            .switch(
                "serialize",
                "Serialize nushell types that cannot be deserialized.",
                Some('s'),
            )
            .param(
                Flag::new("non-roundtrip")
                    .arg(SyntaxShape::OneOf(vec![
                        SyntaxShape::String,
                        SyntaxShape::Nothing,
                    ]))
                    .desc("How to handle values that are non-roundtrippable.")
                    .completion(Completion::new_list(&["error", "null", "lossy"])),
            )
            .param(
                Flag::new("spec")
                    .arg(SyntaxShape::String)
                    .desc("YAML spec version ('1.1' or '1.2' (default)).")
                    .completion(Completion::new_list(&["1.1", "1.2"])),
            )
            .switch("add-directives", "Add YAML document directives.", Some('d'))
            .switch(
                "multiple",
                "Given a list, serialize a multi document stream.",
                Some('m'),
            )
            .named(
                "indent",
                SyntaxShape::Int,
                "Configure the indent.",
                Some('i'),
            )
            .param(
                Flag::new("list-indent")
                    .arg(SyntaxShape::String)
                    .desc("Nested list indentation style ('compact' (default) or 'indented')")
                    .completion(Completion::new_list(&["compact", "indented"])),
            )
            .param(
                Flag::new("quote")
                    .short('q')
                    .arg(SyntaxShape::String)
                    .desc("String quote style ('auto' (default), 'single' or 'double')")
                    .completion(Completion::new_list(&["auto", "single", "double"])),
            )
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Convert table into .yaml/.yml text."
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Outputs a YAML string representing the contents of this table.",
                example: match self.name() {
                    "to yaml" => r#"[[foo bar]; ["1" "2"]] | to yaml"#,
                    "to yml" => r#"[[foo bar]; ["1" "2"]] | to yml"#,
                    _ => unreachable!("only implemented for `yaml` and `yml`"),
                },
                result: Some(Value::test_string("- foo: \"1\"\n  bar: \"2\"\n")),
            },
            Example {
                description: "Convert a nushell specific type into YAML.",
                example: match self.name() {
                    "to yaml" => "$.1.abc | to yaml",
                    "to yml" => "$.1.abc | to yml",
                    _ => unreachable!("only implemented for `yaml` and `yml`"),
                },
                result: Some(Value::test_string("!cell-path $.1.abc\n")),
            },
        ]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let args = ToYamlArgs {
            spec: call.get_flag_const(stack, "spec")?,
            add_directives: call.has_flag_const(working_set, stack, "add-directives")?,
            multiple: call.has_flag_const(working_set, stack, "multiple")?,
            indent: call.get_flag_const(stack, "indent")?,
            list_indent_style: call.get_flag_const(stack, "list-indent")?,
            quote_style: call.get_flag_const(stack, "quote")?,
            non_roundtrip: call.get_flag_const(stack, "non-roundtrip")?,
            serialize: call.has_flag_const(working_set, stack, "serialize")?,
        };
        to_yaml(
            working_set.permanent(),
            Some(working_set),
            stack,
            call,
            input,
            args,
        )
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let args = ToYamlArgs {
            spec: call.get_flag(engine_state, stack, "spec")?,
            add_directives: call.has_flag(engine_state, stack, "add-directives")?,
            multiple: call.has_flag(engine_state, stack, "multiple")?,
            indent: call.get_flag(engine_state, stack, "indent")?,
            list_indent_style: call.get_flag(engine_state, stack, "list-indent")?,
            quote_style: call.get_flag(engine_state, stack, "quote")?,
            non_roundtrip: call.get_flag(engine_state, stack, "non-roundtrip")?,
            serialize: call.has_flag(engine_state, stack, "serialize")?,
        };
        to_yaml(engine_state, None, stack, call, input, args)
    }
}

struct ToYamlArgs {
    spec: Option<nu_heavy_utils::yaml::Spec>,
    add_directives: bool,
    multiple: bool,
    indent: Option<usize>,
    list_indent_style: Option<nu_heavy_utils::yaml::ListIndentStyle>,
    quote_style: Option<nu_heavy_utils::yaml::QuoteStyle>,
    non_roundtrip: Option<Spanned<Option<String>>>,
    serialize: bool,
}

fn to_yaml(
    engine_state: &EngineState,
    working_set: Option<&StateWorkingSet>,
    stack: &Stack,
    call: &Call,
    mut input: PipelineData,
    args: ToYamlArgs,
) -> Result<PipelineData, ShellError> {
    let metadata = input
        .take_metadata()
        .unwrap_or_default()
        .with_content_type(Some(String::from("application/yaml")));
    let value = input.into_value(call.head)?;
    let non_roundtrip = match (
        args.serialize,
        args.non_roundtrip
            .as_ref()
            .map(|nr| nr.item.as_ref().map(|nr| nr.as_ref())),
    ) {
        // matching the spanned is way less comprehendible here, so we expect spans instead
        (false, None | Some(Some("error"))) => NonRoundtrip::Error,
        (true, None) | (_, Some(Some("lossy"))) => NonRoundtrip::Lossy {
            engine_state: Box::new(engine_state.clone()),
        },
        (false, Some(Some("null") | None)) => NonRoundtrip::Null,
        (false, Some(_)) => {
            return Err(ShellError::IncompatibleParametersSingle {
                msg: "expected `error`, `null` or `lossy`".into(),
                span: args.non_roundtrip.expect("non_roundtrip is some").span,
            });
        }
        (true, Some(_)) => {
            return Err(ShellError::IncompatibleParameters {
                left_message: "this is a shorthand to".into(),
                left_span: call
                    .get_flag_span(stack, "serialize")
                    .expect("serialize is some"),
                right_message: "this with `lossy`".into(),
                right_span: args.non_roundtrip.expect("non_roundtrip is some").span,
            });
        }
    };

    let defaults = SerializeOptions::default();
    let options = SerializeOptions::default()
        .with_spec(args.spec.unwrap_or(defaults.spec))
        .with_non_roundtrip(non_roundtrip)
        .with_add_directives(args.add_directives)
        .with_multiple(args.multiple)
        .with_indent(args.indent.unwrap_or(defaults.indent))
        .with_list_indent_style(args.list_indent_style.unwrap_or(defaults.list_indent_style))
        .with_quote_style(args.quote_style.unwrap_or(defaults.quote_style));

    let serialized = match working_set {
        Some(working_set) => {
            nu_heavy_utils::yaml::serialize_const(&value, call.head, options, working_set)
        }
        None => nu_heavy_utils::yaml::serialize(&value, call.head, options),
    };
    serialized.map(|s| PipelineData::value(Value::string(s, call.head), metadata))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_test_support::prelude::{Result, *};

    #[test]
    fn test_examples() -> Result {
        test().examples(TO_YAML)?;
        test().examples(TO_YML)?;
        Ok(())
    }

    #[test]
    fn test_content_type_metadata() -> Result {
        let code = "
            {a: 1, b: 2}
            | to yaml
            | metadata
            | get content_type
        ";

        test().run(code).expect_value_eq("application/yaml")
    }

    #[test]
    fn test_non_roundtrip_lossy_without_serialize() -> Result {
        let lossy: String = test().run("{|| 1 } | to yaml --non-roundtrip lossy")?;
        let serialize: String = test().run("{|| 1 } | to yaml --serialize")?;
        assert_eq!(lossy, serialize);

        let yml_lossy: String = test().run("{|| 1 } | to yml --non-roundtrip lossy")?;
        assert_eq!(yml_lossy, serialize);
        Ok(())
    }
}
