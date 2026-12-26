#[cfg(feature = "sqlite")]
use crate::database::QueryPlan;
use nu_engine::command_prelude::*;
use nu_protocol::{
    PipelineIterator, ast::PathMember, casing::Casing, shell_error::generic::GenericError,
};
use std::{
    collections::{BTreeSet, HashSet},
    hash::{Hash, Hasher},
};

#[derive(Clone)]
pub struct Select;

impl Command for Select {
    fn name(&self) -> &str {
        "select"
    }

    // FIXME: also add support for --skip
    fn signature(&self) -> Signature {
        Signature::build("select")
            .input_output_types(vec![
                (Type::record(), Type::record()),
                (Type::table(), Type::table()),
                (Type::List(Box::new(Type::Any)), Type::Any),
                #[cfg(feature = "sqlite")]
                (
                    Type::Custom("SQLiteQueryBuilder".into()),
                    Type::Custom("SQLiteQueryBuilder".into()),
                ),
            ])
            .switch(
                "optional",
                "Make all cell path members optional (returns `null` for missing values).",
                Some('o'),
            )
            .switch(
                "ignore-case",
                "Make all cell path members case insensitive.",
                None,
            )
            .rest(
                "rest",
                SyntaxShape::CellPath,
                "The columns to select from the table.",
            )
            .allow_variants_without_examples(true)
            .category(Category::Filters)
    }

    fn description(&self) -> &str {
        "Select only these columns or rows from the input. Opposite of `reject`."
    }

    fn extra_description(&self) -> &str {
        "This differs from `get` in that, rather than accessing the given value in the data structure,
it removes all non-selected values from the structure. Hence, using `select` on a table will
produce a table, a list will produce a list, and a record will produce a record."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["pick", "choose", "get", "retain"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let columns: Vec<Value> = call.rest(engine_state, stack, 0)?;
        let mut new_columns: Vec<CellPath> = vec![];
        for col_val in columns {
            let col_span = col_val.span();
            match col_val {
                Value::CellPath { val, .. } => {
                    new_columns.push(val);
                }
                Value::String { val, .. } => {
                    let cv = CellPath {
                        members: vec![PathMember::String {
                            val,
                            span: col_span,
                            optional: false,
                            casing: Casing::Sensitive,
                        }],
                    };
                    new_columns.push(cv);
                }
                Value::Int { val, .. } => {
                    if val < 0 {
                        return Err(ShellError::CantConvert {
                            to_type: "cell path".into(),
                            from_type: "negative number".into(),
                            span: col_span,
                            help: None,
                        });
                    }
                    let cv = CellPath {
                        members: vec![PathMember::Int {
                            val: val as usize,
                            span: col_span,
                            optional: false,
                        }],
                    };
                    new_columns.push(cv);
                }
                x => {
                    return Err(ShellError::CantConvert {
                        to_type: "cell path".into(),
                        from_type: x.get_type().to_string(),
                        span: x.span(),
                        help: None,
                    });
                }
            }
        }
        let optional = call.has_flag(engine_state, stack, "optional")?;
        let ignore_case = call.has_flag(engine_state, stack, "ignore-case")?;
        let span = call.head;

        if optional {
            for cell_path in &mut new_columns {
                cell_path.make_optional();
            }
        }

        if ignore_case {
            for cell_path in &mut new_columns {
                cell_path.make_insensitive();
            }
        }

        select(engine_state, span, new_columns, input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Select a column in a table.",
                example: "[{a: a b: b}] | select a",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "a" => Value::test_string("a")
                })])),
            },
            Example {
                description: "Select a column even if some rows are missing that column.",
                example: "[{a: a0 b: b0} {b: b1}] | select -o a",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "a" => Value::test_string("a0")
                    }),
                    Value::test_record(record! {
                        "a" => Value::test_nothing()
                    }),
                ])),
            },
            Example {
                description: "Select a field in a record.",
                example: "{a: a b: b} | select a",
                result: Some(Value::test_record(record! {
                    "a" => Value::test_string("a")
                })),
            },
            Example {
                description: "Select just the `name` column.",
                example: "ls | select name",
                result: None,
            },
            Example {
                description: "Select the first four rows (this is the same as `first 4`).",
                example: "ls | select 0 1 2 3",
                result: None,
            },
            Example {
                description: "Select multiple columns.",
                example: "[[name type size]; [Cargo.toml toml 1kb] [Cargo.lock toml 2kb]] | select name type",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "name" => Value::test_string("Cargo.toml"),
                        "type" => Value::test_string("toml"),
                    }),
                    Value::test_record(record! {
                        "name" => Value::test_string("Cargo.lock"),
                        "type" => Value::test_string("toml")
                    }),
                ])),
            },
            Example {
                description: "Select multiple columns by spreading a list.",
                example: "let cols = [name type]; [[name type size]; [Cargo.toml toml 1kb] [Cargo.lock toml 2kb]] | select ...$cols",
                result: Some(Value::test_list(vec![
                    Value::test_record(record! {
                        "name" => Value::test_string("Cargo.toml"),
                        "type" => Value::test_string("toml")
                    }),
                    Value::test_record(record! {
                        "name" => Value::test_string("Cargo.lock"),
                        "type" => Value::test_string("toml")
                    }),
                ])),
            },
        ]
    }
}

fn select(
    engine_state: &EngineState,
    call_span: Span,
    columns: Vec<CellPath>,
    mut input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let mut unique_rows: BTreeSet<usize> = BTreeSet::new();

    let mut new_columns: Vec<CellPath> = vec![];
    let mut seen_columns: Option<HashSet<CellPathKey>> =
        (columns.len() > 16).then(|| HashSet::with_capacity(columns.len()));

    for column in columns {
        let CellPath { ref members } = column;
        match members.first() {
            Some(PathMember::Int { val, span, .. }) => {
                if members.len() > 1 {
                    return Err(ShellError::Generic(GenericError::new(
                        "Select only allows row numbers for rows",
                        "extra after row number",
                        *span,
                    )));
                }
                unique_rows.insert(*val);
            }
            _ => {
                push_unique_cell_path(&mut new_columns, &mut seen_columns, column);
            }
        };
    }
    let columns = new_columns;

    let input = if !unique_rows.is_empty() {
        let metadata = input.take_metadata();
        let pipeline_iter: PipelineIterator = input.into_iter();

        NthIterator {
            input: pipeline_iter,
            rows: unique_rows.into_iter().peekable(),
            current: 0,
        }
        .into_pipeline_data_with_metadata(
            call_span,
            engine_state.signals().clone(),
            metadata,
        )
    } else {
        input
    };

    #[cfg(feature = "sqlite")]
    let input = if !columns.is_empty()
        && let PipelineData::Value(Value::Custom { val, .. }, ..) = &input
        && let Some(plan) = QueryPlan::try_from_any(val.as_any())
    {
        // SQLite can project column names it finds under exactly the requested name.
        // Other paths, and names it can't find, use Nushell's cell-path rules on the
        // query's rows.
        let select_columns: Option<Vec<String>> = columns
            .iter()
            .map(|column| match column.members.as_slice() {
                [PathMember::String { val, .. }] => Some(val.clone()),
                _ => None,
            })
            .collect();

        if let Some(select_columns) = select_columns
            && let Some(new_plan) = plan.project_output_columns(&select_columns)
        {
            return Ok(new_plan
                .into_value(call_span)
                .into_pipeline_data_with_metadata(input.metadata_ref().cloned()));
        }

        plan.execute(call_span)?
            .set_metadata(input.metadata_ref().cloned())
    } else {
        input
    };

    let column_names: Vec<String> = columns.iter().map(CellPath::to_column_name).collect();

    match input {
        PipelineData::Value(v, metadata, ..) => {
            let span = v.span();
            match v {
                Value::List {
                    vals: input_vals, ..
                } => Ok(input_vals
                    .into_iter()
                    .map(move |input_val| {
                        if !columns.is_empty() {
                            let mut record = Record::with_capacity(columns.len());
                            for (path, name) in columns.iter().zip(&column_names) {
                                match input_val.follow_cell_path(&path.members) {
                                    Ok(fetcher) => {
                                        record.push(name.clone(), fetcher.into_owned());
                                    }
                                    Err(e) => return Value::error(e, call_span),
                                }
                            }

                            Value::record(record, span)
                        } else {
                            input_val.clone()
                        }
                    })
                    .into_pipeline_data_with_metadata(
                        call_span,
                        engine_state.signals().clone(),
                        metadata,
                    )),
                _ => {
                    if !columns.is_empty() {
                        let mut record = Record::with_capacity(columns.len());

                        for (cell_path, name) in columns.into_iter().zip(column_names) {
                            let result = v.follow_cell_path(&cell_path.members)?;
                            record.push(name, result.into_owned());
                        }

                        Ok(Value::record(record, call_span)
                            .into_pipeline_data_with_metadata(metadata))
                    } else {
                        Ok(v.into_pipeline_data_with_metadata(metadata))
                    }
                }
            }
        }
        PipelineData::ListStream(stream, metadata, ..) => Ok(stream
            .map(move |x| {
                if !columns.is_empty() {
                    let mut record = Record::with_capacity(columns.len());
                    for (path, name) in columns.iter().zip(&column_names) {
                        match x.follow_cell_path(&path.members) {
                            Ok(value) => {
                                record.push(name.clone(), value.into_owned());
                            }
                            Err(e) => return Value::error(e, call_span),
                        }
                    }
                    Value::record(record, call_span)
                } else {
                    x
                }
            })
            .into_pipeline_data_with_metadata(call_span, engine_state.signals().clone(), metadata)),
        _ => Ok(PipelineData::empty()),
    }
}

struct NthIterator {
    input: PipelineIterator,
    rows: std::iter::Peekable<std::collections::btree_set::IntoIter<usize>>,
    current: usize,
}

impl Iterator for NthIterator {
    type Item = Value;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let row = self.rows.peek()?;
            if self.current == *row {
                self.rows.next();
                self.current += 1;
                return self.input.next();
            } else {
                self.current += 1;
                let skipped = self.input.next()?;
                if skipped.is_error() {
                    return Some(skipped);
                }
                continue;
            }
        }
    }
}

pub(crate) struct CellPathKey(CellPath);

impl PartialEq for CellPathKey {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_casing(&other.0)
    }
}

impl Eq for CellPathKey {}

impl Hash for CellPathKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.members.len().hash(state);
        for member in &self.0.members {
            match member {
                PathMember::String { val, optional, .. } => {
                    0u8.hash(state);
                    val.hash(state);
                    optional.hash(state);
                }
                PathMember::Int { val, optional, .. } => {
                    1u8.hash(state);
                    val.hash(state);
                    optional.hash(state);
                }
            }
        }
    }
}

pub(crate) fn push_unique_cell_path(
    out: &mut Vec<CellPath>,
    seen: &mut Option<HashSet<CellPathKey>>,
    column: CellPath,
) -> bool {
    match seen {
        Some(set) => {
            if set.insert(CellPathKey(column.clone())) {
                out.push(column);
                true
            } else {
                false
            }
        }
        None => {
            if !out.iter().any(|c| c.eq_ignore_casing(&column)) {
                out.push(column);
                true
            } else {
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(Select)
    }

    #[test]
    fn dedup_cell_paths_preserves_order_and_ignores_casing() {
        let span = Span::test_data();
        let member = |val: &str, casing: Casing, optional: bool| PathMember::String {
            val: val.to_string(),
            span,
            optional,
            casing,
        };
        let mut out = Vec::new();
        let mut seen = Some(HashSet::new());

        assert!(push_unique_cell_path(
            &mut out,
            &mut seen,
            CellPath {
                members: vec![member("a", Casing::Sensitive, false)]
            }
        ));
        assert!(!push_unique_cell_path(
            &mut out,
            &mut seen,
            CellPath {
                members: vec![member("a", Casing::Insensitive, false)]
            }
        ));
        assert!(push_unique_cell_path(
            &mut out,
            &mut seen,
            CellPath {
                members: vec![member("a", Casing::Sensitive, true)]
            }
        ));
        assert!(push_unique_cell_path(
            &mut out,
            &mut seen,
            CellPath {
                members: vec![member("b", Casing::Sensitive, false)]
            }
        ));
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].to_column_name(), "a");
        assert_eq!(out[2].to_column_name(), "b");
    }
}
