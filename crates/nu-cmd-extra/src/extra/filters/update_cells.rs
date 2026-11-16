use nu_engine::{ClosureEval, command_prelude::*};
use nu_protocol::{
    DeprecationEntry, DeprecationType, PipelineIterator, ReportMode, engine::Closure,
    shell_error::eval_block_with_input::EvalBlockWithInputError,
};
use std::collections::HashSet;

#[derive(Clone)]
pub struct UpdateCells;

impl Command for UpdateCells {
    fn name(&self) -> &str {
        "update cells"
    }

    fn signature(&self) -> Signature {
        Signature::build("update cells")
            .input_output_types(vec![
                (Type::table(), Type::table()),
                (Type::record(), Type::record()),
            ])
            .required(
                "closure",
                SyntaxShape::Closure(Some(vec![SyntaxShape::Any])),
                "The closure to run an update for each cell.",
            )
            .rest(
                "rest",
                SyntaxShape::Any,
                "The columns to update. If no columns are given and `--columns` isn't used, every column is updated.",
            )
            .named(
                "columns",
                SyntaxShape::List(Box::new(SyntaxShape::Any)),
                "List of columns to update (deprecated).",
                Some('c'),
            )
            .switch(
                "recursive",
                "Descend into nested records and lists, running the closure on every leaf value.",
                Some('r'),
            )
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Update the table cells."
    }

    fn extra_description(&self) -> &str {
        "By default the closure runs once per cell, so a cell holding a record or list is passed to the closure whole.
With `--recursive`, nested records and lists are descended into instead and the closure runs on each leaf value inside them."
    }

    fn deprecation_info(&self) -> Vec<DeprecationEntry> {
        vec![DeprecationEntry {
            ty: DeprecationType::Flag("columns".into()),
            report_mode: ReportMode::FirstUse,
            since: Some("0.117.0".into()),
            expected_removal: None,
            help: Some(
                "Pass the columns as rest arguments instead: `update cells { ... } col1 col2`."
                    .into(),
            ),
        }]
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Update the zero value cells to empty strings.",
                example: r#"[
        ["2021-04-16", "2021-06-10", "2021-09-18", "2021-10-15", "2021-11-16", "2021-11-17", "2021-11-18"];
        [          37,            0,            0,            0,           37,            0,            0]
    ] | update cells { |value|
          if $value == 0 {
            ""
          } else {
            $value
          }
    }"#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "2021-04-16" => Value::test_int(37),
                    "2021-06-10" => Value::test_string(""),
                    "2021-09-18" => Value::test_string(""),
                    "2021-10-15" => Value::test_string(""),
                    "2021-11-16" => Value::test_int(37),
                    "2021-11-17" => Value::test_string(""),
                    "2021-11-18" => Value::test_string(""),
                })])),
            },
            Example {
                description: "Update the zero value cells to empty strings in 2 last columns.",
                example: r#"[
        ["2021-04-16", "2021-06-10", "2021-09-18", "2021-10-15", "2021-11-16", "2021-11-17", "2021-11-18"];
        [          37,            0,            0,            0,           37,            0,            0]
    ] | update cells { |value|
            if $value == 0 {
              ""
            } else {
              $value
            }
    } "2021-11-18" "2021-11-17""#,
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "2021-04-16" => Value::test_int(37),
                    "2021-06-10" => Value::test_int(0),
                    "2021-09-18" => Value::test_int(0),
                    "2021-10-15" => Value::test_int(0),
                    "2021-11-16" => Value::test_int(37),
                    "2021-11-17" => Value::test_string(""),
                    "2021-11-18" => Value::test_string(""),
                })])),
            },
            Example {
                example: "{a: 1, b: 2, c: 3} | update cells { $in + 10 }",
                description: "Update each value in a record.",
                result: Some(Value::test_record(record! {
                    "a" => Value::test_int(11),
                    "b" => Value::test_int(12),
                    "c" => Value::test_int(13),
                })),
            },
            Example {
                example: "{a: 1, b: {c: 2, d: [3, 4]}} | update cells --recursive { $in * 10 }",
                description: "Update every leaf value in a nested record.",
                result: Some(Value::test_record(record! {
                    "a" => Value::test_int(10),
                    "b" => Value::test_record(record! {
                        "c" => Value::test_int(20),
                        "d" => Value::test_list(vec![Value::test_int(30), Value::test_int(40)]),
                    }),
                })),
            },
            Example {
                example: "{a: 1, b: 2, c: 3} | update cells --columns [a c] { $in * 10 }",
                description: "Update only the listed columns with the deprecated `--columns` flag.",
                result: Some(Value::test_record(record! {
                    "a" => Value::test_int(10),
                    "b" => Value::test_int(2),
                    "c" => Value::test_int(30),
                })),
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        mut input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let closure: Closure = call.req(engine_state, stack, 0)?;
        let recursive = call.has_flag(engine_state, stack, "recursive")?;
        let flag_columns: Option<Value> = call.get_flag(engine_state, stack, "columns")?;
        // `-c []` has always meant "update no columns", and an empty spread like
        // `...[]` means the same, so only passing no columns at all updates every column.
        let columns: Option<HashSet<String>> =
            if flag_columns.is_none() && !call.has_positional_args(stack, 1) {
                None
            } else {
                let flag_columns = match flag_columns {
                    Some(val) => val.into_list()?,
                    None => vec![],
                };
                let rest_columns: Vec<Value> = call.rest(engine_state, stack, 1)?;
                Some(
                    flag_columns
                        .into_iter()
                        .chain(rest_columns)
                        .map(Value::coerce_into_string)
                        .collect::<Result<HashSet<String>, ShellError>>()?,
                )
            };

        let span = input.span();
        match input {
            PipelineData::Value(Value::Record { ref mut val, .. }, ..) => {
                // SAFETY: we have a value in the input, so we must have a span
                let span = span.expect("value had no span");
                let val = val.to_mut();
                update_record(
                    val,
                    &mut ClosureEval::try_new(engine_state, stack, closure, head)?,
                    span,
                    columns.as_ref(),
                    recursive,
                )?;
                Ok(input)
            }
            _ => {
                let metadata = input.take_metadata();
                Ok(UpdateCellIterator {
                    iter: input.into_iter(),
                    closure: ClosureEval::try_new(engine_state, stack, closure, head)?,
                    columns,
                    recursive,
                    span: head,
                }
                .into_pipeline_data(head, engine_state.signals().clone())
                .set_metadata(metadata))
            }
        }
    }
}

/// Run the closure on the cells of `record`, optionally restricted to `cols`.
///
/// The column filter only applies to the top level; with `recursive`
/// every leaf below a selected column is visited.
fn update_record(
    record: &mut Record,
    closure: &mut ClosureEval,
    span: Span,
    cols: Option<&HashSet<String>>,
    recursive: bool,
) -> Result<(), ShellError> {
    for (col, val) in record.iter_mut() {
        if cols.is_none_or(|columns| columns.contains(col)) {
            *val = update_cell(closure, span, std::mem::take(val), recursive)?;
        }
    }
    Ok(())
}

/// Update a single cell: either run the closure on it directly, or (when `recursive`)
/// descend through nested records and lists and run the closure on each leaf.
fn update_cell(
    closure: &mut ClosureEval,
    span: Span,
    value: Value,
    recursive: bool,
) -> Result<Value, ShellError> {
    if !recursive {
        return eval_value(closure, span, value);
    }
    match value {
        Value::Record { mut val, .. } => {
            update_record(val.to_mut(), closure, span, None, true)?;
            Ok(Value::record(val.into_owned(), span))
        }
        Value::List { mut vals, .. } => {
            for item in vals.to_mut() {
                *item = update_cell(closure, span, std::mem::take(item), true)?;
            }
            Ok(Value::list(vals.into_owned(), span))
        }
        leaf => eval_value(closure, span, leaf),
    }
}

struct UpdateCellIterator {
    iter: PipelineIterator,
    closure: ClosureEval,
    columns: Option<HashSet<String>>,
    recursive: bool,
    span: Span,
}

impl Iterator for UpdateCellIterator {
    type Item = Value;

    fn next(&mut self) -> Option<Self::Item> {
        let mut value = self.iter.next()?;

        // An item that holds an error has no cells to update, and replacing it would lose the error.
        if value.is_error() {
            return Some(value);
        }

        let result = if let Value::Record { val, .. } = &mut value {
            let val = val.to_mut();
            update_record(
                val,
                &mut self.closure,
                self.span,
                self.columns.as_ref(),
                self.recursive,
            )
            .map(|()| value)
        } else {
            update_cell(&mut self.closure, self.span, value, self.recursive)
        };

        Some(result.unwrap_or_else(|err| Value::error(err, self.span)))
    }
}

fn eval_value(closure: &mut ClosureEval, span: Span, value: Value) -> Result<Value, ShellError> {
    let input_span = value.span();
    let input_is_error = value.is_error();
    closure
        .run_with_value(value)
        .and_then(|data| data.into_value(span))
        .map_err(|err| {
            if input_is_error {
                err
            } else {
                EvalBlockWithInputError::wrap(
                    err,
                    input_span,
                    EvalBlockWithInputError::SOURCE_VALUE,
                )
            }
        })
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(UpdateCells)
    }
}
