use nu_plugin::{EngineInterface, EvaluatedCall, PluginCommand};
use nu_protocol::{Category, Example, LabeledError, PipelineData, Signature, Span, Type, Value};

use crate::ExamplePlugin;

/// `<list> | example sum`
pub struct Sum;

impl PluginCommand for Sum {
    type Plugin = ExamplePlugin;

    fn name(&self) -> &str {
        "example sum"
    }

    fn description(&self) -> &str {
        "Example stream consumer for a list of values"
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![
                (Type::List(Type::Int.into()), Type::Int),
                (Type::List(Type::Float.into()), Type::Float),
            ])
            .category(Category::Experimental)
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["example"]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![Example {
            example: "example seq 1 5 | example sum",
            description: "sum values from 1 to 5",
            result: Some(Value::test_int(15)),
        }]
    }

    fn run(
        &self,
        _plugin: &ExamplePlugin,
        _engine: &EngineInterface,
        call: &EvaluatedCall,
        input: PipelineData,
    ) -> Result<PipelineData, LabeledError> {
        let mut acc = IntOrFloat::Int(0);
        for value in input {
            let span = value.span();
            if let Ok(n) = value.as_int() {
                acc.add_i64(n, span)?;
            } else if let Ok(n) = value.as_float() {
                acc.add_f64(n);
            } else {
                return Err(LabeledError::new("Sum only accepts ints and floats")
                    .with_label(format!("found {} in input", value.get_type()), span)
                    .with_label("can't be used here", call.head));
            }
        }
        Ok(PipelineData::value(acc.to_value(call.head), None))
    }
}

/// Accumulates numbers into either an int or a float. Changes type to float on the first
/// float received.
#[derive(Clone, Copy)]
enum IntOrFloat {
    Int(i64),
    Float(f64),
}

impl IntOrFloat {
    pub(crate) fn add_i64(&mut self, n: i64, span: Span) -> Result<(), LabeledError> {
        match self {
            IntOrFloat::Int(v) => {
                *v = v.checked_add(n).ok_or_else(|| {
                    LabeledError::new("Sum overflowed")
                        .with_label("int addition overflowed here", span)
                })?;
            }
            IntOrFloat::Float(v) => {
                *v += n as f64;
            }
        }
        Ok(())
    }

    pub(crate) fn add_f64(&mut self, n: f64) {
        match self {
            IntOrFloat::Int(v) => {
                *self = IntOrFloat::Float(*v as f64 + n);
            }
            IntOrFloat::Float(v) => {
                *v += n;
            }
        }
    }

    pub(crate) fn to_value(self, span: Span) -> Value {
        match self {
            IntOrFloat::Int(v) => Value::int(v, span),
            IntOrFloat::Float(v) => Value::float(v, span),
        }
    }
}

#[test]
fn test_examples() -> Result<(), nu_protocol::ShellError> {
    use nu_plugin_test_support::PluginTest;
    PluginTest::new("example", ExamplePlugin.into())?.test_command_examples(&Sum)
}

#[test]
fn sum_overflow_points_to_the_input() {
    let span = Span::new(11, 12);
    for (limit, delta) in [(i64::MAX, 1), (i64::MIN, -1)] {
        let mut acc = IntOrFloat::Int(limit);
        let err = acc.add_i64(delta, span).unwrap_err();
        assert_eq!(err.msg, "Sum overflowed");
        assert_eq!(err.labels[0].span, span);
    }
}

#[test]
fn sum_boundaries_and_float_promotion() -> Result<(), nu_protocol::ShellError> {
    use nu_plugin_test_support::PluginTest;
    let mut test = PluginTest::new("example", ExamplePlugin.into())?;
    let error = test
        .eval("try { [9223372036854775807 1] | example sum } catch {|e| $e.msg }")?
        .into_value(Span::test_data())?;
    assert_eq!(error, Value::test_string("Sum overflowed"));
    let int = Value::test_int;
    let float = Value::test_float;
    for (input, expected) in [
        (vec![int(1), int(2)], int(3)),
        (vec![int(i64::MAX - 1), int(1)], int(i64::MAX)),
        (vec![int(i64::MIN + 1), int(-1)], int(i64::MIN)),
        (vec![int(i64::MAX), int(-1)], int(i64::MAX - 1)),
        (vec![int(i64::MIN), int(1)], int(i64::MIN + 1)),
        (vec![int(1), float(0.5), int(2)], float(3.5)),
        (
            vec![int(i64::MAX), float(0.0), int(1)],
            float(i64::MAX as f64 + 1.0),
        ),
    ] {
        let data = PipelineData::value(Value::test_list(input), None);
        let result = test
            .eval_with("example sum", data)?
            .into_value(Span::test_data())?;
        assert_eq!(result, expected);
    }
    Ok(())
}
