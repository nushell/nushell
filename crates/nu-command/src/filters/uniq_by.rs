pub use super::uniq;
use nu_engine::{ClosureEval, command_prelude::*};
use nu_protocol::{ast::PathMember, casing::Casing};

#[derive(Clone)]
pub struct UniqBy;

impl Command for UniqBy {
    fn name(&self) -> &str {
        "uniq-by"
    }

    fn reads(&self) -> nu_protocol::engine::Reads {
        nu_protocol::engine::Reads::Nothing
    }

    fn signature(&self) -> Signature {
        Signature::build("uniq-by")
            .hands_rows()
            .follows(Follows::Input)
            .columns(Some("count"), [("value", Type::Any), ("count", Type::Int)])
            .input_output_types(vec![
                (Type::table(), Type::table()),
                (
                    Type::List(Box::new(Type::Any)),
                    Type::List(Box::new(Type::Any)),
                ),
            ])
            .param(
                PositionalArg::new(
                    "columns",
                    SyntaxShape::OneOf(vec![
                        SyntaxShape::CellPath,
                        SyntaxShape::Closure(None),
                        SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                    ]),
                )
                .desc("The cell path(s) or closure(s) to filter by.")
                .completion(Completion::Builtin(BuiltinCompletion::Column))
                .rest(),
            )
            .switch(
                "count",
                "Return a table containing the distinct input values together with their counts.",
                Some('c'),
            )
            .switch(
                "keep-last",
                "Keep the last occurrence of each unique value, in the position of its first occurrence.",
                Some('l'),
            )
            .switch(
                "repeated",
                "Return the input values that occur more than once.",
                Some('d'),
            )
            .switch(
                "ignore-case",
                "Ignore differences in case when comparing input values.",
                Some('i'),
            )
            .switch(
                "unique",
                "Return the input values that occur once only.",
                Some('u'),
            )
            .allow_variants_without_examples(true)
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Return the distinct values in the input by the given cell path(s) or closure(s)."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["distinct", "deduplicate"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let key_vals: Vec<Value> = call.rest(engine_state, stack, 0)?;

        if key_vals.is_empty() {
            return Err(ShellError::MissingParameter {
                param_name: "columns".into(),
                span: head,
            });
        }

        let keys = key_vals
            .into_iter()
            .map(|val| match val {
                Value::CellPath { val, .. } => Ok(UniqKey::CellPath(val)),
                Value::Closure { val, .. } => Ok(UniqKey::Closure(Box::new(ClosureEval::try_new(
                    engine_state,
                    stack,
                    *val,
                    head,
                )?))),
                // A string names one column literally, even if it contains a dot.
                Value::String {
                    val, internal_span, ..
                } => Ok(UniqKey::CellPath(CellPath {
                    members: vec![PathMember::string(
                        val,
                        false,
                        Casing::Sensitive,
                        internal_span,
                    )],
                })),
                _ => Err(ShellError::TypeMismatch {
                    err_message: "Cannot filter using a value which is not a cell path or closure"
                        .into(),
                    span: val.span(),
                }),
            })
            .collect::<Result<Vec<_>, _>>()?;

        let metadata = input.take_metadata();
        let mapper = Box::new(item_mapper_by_key(keys));

        let vec = input.into_iter().collect_values()?;
        uniq(engine_state, stack, call, vec, mapper, metadata)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Get rows from table filtered by column uniqueness.",
                example: "[[fruit count]; [apple 9] [apple 2] [pear 3] [orange 7]] | uniq-by fruit",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "fruit" => Value::test_string("apple"),
                        "count" => Value::test_int(9),
                    }),
                    Value::test_record(record! {
                        "fruit" => Value::test_string("pear"),
                        "count" => Value::test_int(3),
                    }),
                    Value::test_record(record! {
                        "fruit" => Value::test_string("orange"),
                        "count" => Value::test_int(7),
                    }),
                ])),
            },
            Example {
                description: "Get rows from table filtered by column uniqueness, keeping the last occurrence of each duplicate.",
                example: "[[fruit count]; [apple 9] [apple 2] [pear 3] [orange 7]] | uniq-by fruit --keep-last",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "fruit" => Value::test_string("apple"),
                        "count" => Value::test_int(2),
                    }),
                    Value::test_record(record! {
                        "fruit" => Value::test_string("pear"),
                        "count" => Value::test_int(3),
                    }),
                    Value::test_record(record! {
                        "fruit" => Value::test_string("orange"),
                        "count" => Value::test_int(7),
                    }),
                ])),
            },
            Example {
                description: "Get the rows whose column value occurs more than once.",
                example: "[[fruit count]; [apple 9] [apple 2] [pear 3]] | uniq-by fruit --repeated",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "fruit" => Value::test_string("apple"),
                    "count" => Value::test_int(9),
                })])),
            },
            Example {
                description: "Count how many times each distinct value occurs.",
                example: "[[fruit count]; [apple 9] [apple 2] [pear 3]] | uniq-by fruit --count",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "value" => Value::test_record(record! {
                            "fruit" => Value::test_string("apple"),
                            "count" => Value::test_int(9),
                        }),
                        "count" => Value::test_int(2),
                    }),
                    Value::test_record(record! {
                        "value" => Value::test_record(record! {
                            "fruit" => Value::test_string("pear"),
                            "count" => Value::test_int(3),
                        }),
                        "count" => Value::test_int(1),
                    }),
                ])),
            },
            Example {
                description: "Treat values that differ only in case as duplicates.",
                example: "[[fruit count]; [apple 9] [Apple 2] [pear 3]] | uniq-by fruit --ignore-case",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "fruit" => Value::test_string("apple"),
                        "count" => Value::test_int(9),
                    }),
                    Value::test_record(record! {
                        "fruit" => Value::test_string("pear"),
                        "count" => Value::test_int(3),
                    }),
                ])),
            },
            Example {
                description: "Return only the values that occur once.",
                example: "[[fruit count]; [apple 9] [apple 2] [pear 3]] | uniq-by fruit --unique",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "fruit" => Value::test_string("pear"),
                    "count" => Value::test_int(3),
                })])),
            },
            Example {
                description: "Get rows from table filtered by a nested cell path.",
                example: "[{a: 1, b: {c: 10}}, {a: 2, b: {c: 10}}, {a: 3, b: {c: 20}}] | uniq-by b.c",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "a" => Value::test_int(1),
                        "b" => Value::test_record(record! { "c" => Value::test_int(10) }),
                    }),
                    Value::test_record(record! {
                        "a" => Value::test_int(3),
                        "b" => Value::test_record(record! { "c" => Value::test_int(20) }),
                    }),
                ])),
            },
            Example {
                description: "Get items filtered by uniqueness using a closure.",
                example: "[[2 50] [10 1] [3 50]] | uniq-by { last }",
                result: Some(Value::test_list(vec![
                    Value::test_list(vec![Value::test_int(2), Value::test_int(50)]),
                    Value::test_list(vec![Value::test_int(10), Value::test_int(1)]),
                ])),
            },
        ]
    }
}

enum UniqKey {
    CellPath(CellPath),
    Closure(Box<ClosureEval>),
}

fn item_mapper_by_key(
    mut keys: Vec<UniqKey>,
) -> impl FnMut(crate::ItemMapperState) -> Result<crate::ValueCounter, ShellError> {
    move |ms: crate::ItemMapperState| -> Result<crate::ValueCounter, ShellError> {
        let item_column_values = keys
            .iter_mut()
            .map(|key| match key {
                UniqKey::CellPath(cell_path) => ms
                    .item
                    .follow_cell_path(&cell_path.members)
                    .map(|value| value.into_owned()),
                UniqKey::Closure(closure_eval) => closure_eval
                    .run_with_value(ms.item.clone())?
                    .into_value(ms.head),
            })
            .collect::<Result<Vec<_>, _>>()?;

        let col_vals = Value::list(item_column_values, ms.head);

        Ok(crate::ValueCounter::new_vals_to_compare(
            ms.item,
            ms.flag_ignore_case,
            col_vals,
            ms.index,
            ms.head,
        ))
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(UniqBy)
    }
}
