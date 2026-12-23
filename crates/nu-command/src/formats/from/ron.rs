use nu_engine::command_prelude::*;
use ron::Value as RonValue;

#[derive(Clone)]
pub struct FromRon;

impl Command for FromRon {
    fn name(&self) -> &str {
        "from ron"
    }

    fn signature(&self) -> Signature {
        Signature::build("from ron")
            .input_output_types(vec![(Type::String, Type::Any)])
            .category(Category::Formats)
    }

    fn description(&self) -> &str {
        "Parse text as Rusty Object Notation (RON) and create structured data. \
        NOTE: cannot parse enums, and Some evaluates to the value it contains."
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let span = call.head;
        let (string_input, span, metadata) = input.collect_string_strict(span)?;

        Ok(convert_string_to_value(string_input, span)?
            .into_pipeline_data_with_metadata(metadata.map(|md| md.with_content_type(None))))
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                example: "'(a: 1, b: \"hello\")' | from ron",
                description: "Converts a RON map string to a Nushell record.",
                result: Some(Value::test_record(record! {
                    "a" => Value::test_int(1),
                    "b" => Value::test_string("hello"),
                })),
            },
            Example {
                example: "'(1, 2, 3)' | from ron",
                description: "Converts a RON tuple string to a Nushell list.",
                result: Some(Value::test_list(vec![
                    Value::test_int(1),
                    Value::test_int(2),
                    Value::test_int(3),
                ])),
            },
        ]
    }
}

fn convert_ron_to_value(value: &RonValue, span: Span) -> Result<Value, ShellError> {
    match value {
        RonValue::Bool(b) => Ok(Value::bool(*b, span)),
        RonValue::Char(c) => Ok(Value::string(c.to_string(), span)),
        RonValue::Number(n) => match *n {
            ron::Number::F32(f) => Ok(Value::float(f64::from(f.get()), span)),
            ron::Number::F64(f) => Ok(Value::float(f.get(), span)),
            ron::Number::I64(i) => Ok(Value::int(i, span)),
            ron::Number::U64(u) => {
                i64::try_from(u)
                    .map(|i| Value::int(i, span))
                    .map_err(|_| ShellError::CantConvert {
                        to_type: "int".into(),
                        from_type: "u64".into(),
                        span,
                        help: Some(format!("{u} is larger than the largest int")),
                    })
            }
            // I8 through U32 fit in an f64 exactly
            other => Ok(Value::int(other.into_f64() as i64, span)),
        },
        RonValue::String(s) => Ok(Value::string(s.clone(), span)),
        RonValue::Option(opt) => match opt {
            Some(v) => convert_ron_to_value(v, span),
            None => Ok(Value::nothing(span)),
        },
        RonValue::Bytes(b) => Ok(Value::binary(b.clone(), span)),
        RonValue::Seq(seq) => {
            let v = seq
                .iter()
                .map(|x| convert_ron_to_value(x, span))
                .collect::<Result<Vec<Value>, _>>()?;
            Ok(Value::list(v, span))
        }
        RonValue::Map(map) => {
            let mut record = Record::new();

            for (k, v) in map.iter() {
                let key = match k {
                    RonValue::String(s) => s.clone(),
                    RonValue::Char(c) => c.to_string(),
                    RonValue::Number(_) => convert_ron_to_value(k, span)?.coerce_into_string()?,
                    RonValue::Bool(b) => b.to_string(),
                    _ => {
                        return Err(ShellError::InvalidValue {
                            valid: "key".into(),
                            actual: format!("{:?}", k),
                            span,
                        });
                    }
                };

                if record.contains(&key) {
                    return Err(ShellError::InvalidValue {
                        valid: "unique record key".into(),
                        actual: key,
                        span,
                    });
                }

                record.push(key, convert_ron_to_value(v, span)?);
            }

            Ok(Value::record(record, span))
        }
        RonValue::Unit => Ok(Value::nothing(span)),
    }
}

pub(crate) fn convert_string_to_value(
    string_input: String,
    span: Span,
) -> Result<Value, ShellError> {
    let result: Result<RonValue, ron::error::SpannedError> = ron::from_str(&string_input);
    match result {
        Ok(value) => match convert_ron_to_value(&value, span) {
            Ok(v) => Ok(v),
            Err(e) => Err(e),
        },
        Err(err) => Err(ShellError::CantConvert {
            to_type: "structured ron data".into(),
            from_type: "string".into(),
            span,
            help: Some(err.to_string()),
        }),
    }
}
//Ok(convert_ron_to_value(&value, span)),
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(FromRon)
    }

    #[test]
    fn string_to_ron_value_passes() {
        let input_string = String::from(r#"(name: "test", count: 42)"#);
        let span = Span::test_data();
        let result = convert_string_to_value(input_string, span);
        assert!(result.is_ok());
    }
}
