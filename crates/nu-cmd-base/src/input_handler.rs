use nu_protocol::{
    ListStream, PipelineData, PipelineMetadata, ShellError, Signals, Span, Value,
    ast::{CellPath, PathMember},
};
use std::sync::Arc;

pub trait CmdArgument {
    fn take_cell_paths(&mut self) -> Option<Vec<CellPath>>;
}

/// Arguments with only cell_path.
///
/// If commands is going to use `operate` function, and it only required optional cell_paths
/// Using this to simplify code.
pub struct CellPathOnlyArgs {
    cell_paths: Option<Vec<CellPath>>,
}

impl CellPathOnlyArgs {
    pub const fn empty() -> Self {
        CellPathOnlyArgs { cell_paths: None }
    }
}

impl CmdArgument for CellPathOnlyArgs {
    fn take_cell_paths(&mut self) -> Option<Vec<CellPath>> {
        self.cell_paths.take()
    }
}

impl From<Vec<CellPath>> for CellPathOnlyArgs {
    fn from(cell_paths: Vec<CellPath>) -> Self {
        Self {
            cell_paths: (!cell_paths.is_empty()).then_some(cell_paths),
        }
    }
}

/// Normalized representation of a cell path when operating on a sequence
/// (`Value::List`, `Value::Range`, iterable `Value::Custom`, or `PipelineData::ListStream`).
enum SequencePath {
    /// Targets a single row/index in the sequence.
    Row {
        index: usize,
        span: Span,
        optional: bool,
        /// Remaining path members inside that row. Empty means transform the row itself.
        rest: Vec<PathMember>,
    },
    /// Applies to every row/element in the sequence.
    PerRow(Vec<PathMember>),
}

struct RowOp<C, A> {
    cmd: C,
    arg: A,
    span: Span,
}

fn has_sequence_row_path(column_paths: &[CellPath]) -> bool {
    column_paths.iter().any(|path| {
        matches!(path.members.first(), Some(PathMember::Int { .. }))
            || Value::try_put_int_path_member_on_top(&path.members).is_some()
    })
}

fn into_sequence_paths(column_paths: Vec<CellPath>) -> Vec<SequencePath> {
    column_paths
        .into_iter()
        .map(|path| {
            let members = match path.members.first() {
                Some(PathMember::Int { .. }) => path.members,
                _ => match Value::try_put_int_path_member_on_top(&path.members) {
                    Some(reordered) => reordered,
                    None => return SequencePath::PerRow(path.members),
                },
            };
            let mut iter = members.into_iter();
            if let Some(PathMember::Int {
                val: index,
                span,
                optional,
            }) = iter.next()
            {
                SequencePath::Row {
                    index,
                    span,
                    optional,
                    rest: iter.collect(),
                }
            } else {
                SequencePath::PerRow(Vec::new())
            }
        })
        .collect()
}

fn check_row_bounds(paths: &[SequencePath], len: usize) -> Result<(), ShellError> {
    for path in paths {
        if let SequencePath::Row {
            index,
            span,
            optional: false,
            ..
        } = path
            && *index >= len
        {
            return if len == 0 {
                Err(ShellError::AccessEmptyContent { span: *span })
            } else {
                Err(ShellError::AccessBeyondEnd {
                    max_idx: len - 1,
                    span: *span,
                })
            };
        }
    }
    Ok(())
}

fn update_value_cell_path<C, A>(
    v: &mut Value,
    members: &[PathMember],
    cmd: C,
    arg: &Arc<A>,
    span: Span,
) -> Result<(), ShellError>
where
    A: Send + Sync + 'static,
    C: Fn(&Value, &A, Span) -> Value + Send + Sync + 'static + Clone + Copy,
{
    let opt = arg.clone();
    v.update_cell_path(
        members,
        Box::new(move |old| match old {
            // Propagate errors inside the input
            Value::Error { .. } => old.clone(),
            _ => cmd(old, &opt, span),
        }),
    )
}

fn apply_paths_to_row<C, A>(
    mut v: Value,
    row_idx: usize,
    paths: &[SequencePath],
    cmd: C,
    arg: &Arc<A>,
    span: Span,
) -> Value
where
    A: Send + Sync + 'static,
    C: Fn(&Value, &A, Span) -> Value + Send + Sync + 'static + Clone + Copy,
{
    if v.is_error() {
        return v;
    }

    for path in paths {
        match path {
            SequencePath::Row { index, rest, .. } => {
                if *index != row_idx {
                    continue;
                }
                if rest.is_empty() {
                    v = cmd(&v, arg, span);
                    if v.is_error() {
                        return v;
                    }
                } else if let Err(error) = update_value_cell_path(&mut v, rest, cmd, arg, span) {
                    return Value::error(error, span);
                }
            }
            SequencePath::PerRow(members) => {
                if let Err(error) = update_value_cell_path(&mut v, members, cmd, arg, span) {
                    return Value::error(error, span);
                }
            }
        }
    }
    v
}

fn map_paths<C, A>(
    op: RowOp<C, A>,
    input: PipelineData,
    column_paths: Vec<CellPath>,
    signals: &Signals,
) -> Result<PipelineData, ShellError>
where
    A: Send + Sync + 'static,
    C: Fn(&Value, &A, Span) -> Value + Send + Sync + 'static + Clone + Copy,
{
    let arg = Arc::new(op.arg);
    let cmd = op.cmd;
    let span = op.span;
    input.map(
        move |mut v| {
            if v.is_error() {
                return v;
            }
            for path in &column_paths {
                if let Err(error) = update_value_cell_path(&mut v, &path.members, cmd, &arg, span) {
                    return Value::error(error, span);
                }
            }
            v
        },
        signals,
    )
}

fn operate_sequence_iter<C, A, I>(
    op: RowOp<C, A>,
    mut iter: I,
    stream_span: Span,
    metadata: Option<PipelineMetadata>,
    seq_paths: Vec<SequencePath>,
    signals: &Signals,
) -> Result<PipelineData, ShellError>
where
    A: Send + Sync + 'static,
    C: Fn(&Value, &A, Span) -> Value + Send + Sync + 'static + Clone + Copy,
    I: Iterator<Item = Value> + Send + 'static,
{
    let max_required_row = seq_paths
        .iter()
        .filter_map(|p| match p {
            SequencePath::Row {
                index,
                optional: false,
                ..
            } => Some(*index),
            _ => None,
        })
        .max();

    let mut pre_elems = Vec::new();
    if let Some(max_req) = max_required_row {
        // Cap pre-allocation so a huge out-of-bounds index on a short stream cannot OOM.
        pre_elems.reserve(max_req.saturating_add(1).min(1024));
        for _ in 0..=max_req {
            signals.check(&op.span)?;
            if let Some(v) = iter.next() {
                pre_elems.push(v);
            } else {
                signals.check(&op.span)?;
                // Stream ended before reaching `max_req`. Surface any error item we already read
                // before discarding `pre_elems`, then report the first out-of-bounds required path.
                let len = pre_elems.len();
                for v in pre_elems.drain(..) {
                    if let Value::Error { error, .. } = v {
                        return Err(*error);
                    }
                }
                check_row_bounds(&seq_paths, len)?;
                break;
            }
        }
    }

    let has_per_row = seq_paths
        .iter()
        .any(|p| matches!(p, SequencePath::PerRow(_)));
    let max_any_row = seq_paths
        .iter()
        .filter_map(|p| match p {
            SequencePath::Row { index, .. } => Some(*index),
            _ => None,
        })
        .max();

    let arg = Arc::new(op.arg);
    let cmd = op.cmd;
    let span = op.span;

    if !has_per_row && max_any_row.is_none_or(|m| m < pre_elems.len()) {
        // No column-only paths and every target row is inside `pre_elems`, so the remaining
        // stream passes through untouched without per-row mapping overhead.
        Ok(PipelineData::list_stream(
            ListStream::new(
                pre_elems
                    .into_iter()
                    .enumerate()
                    .map(move |(idx, v)| apply_paths_to_row(v, idx, &seq_paths, cmd, &arg, span))
                    .chain(iter),
                stream_span,
                signals.clone(),
            ),
            metadata,
        ))
    } else {
        Ok(PipelineData::list_stream(
            ListStream::new(
                pre_elems
                    .into_iter()
                    .chain(iter)
                    .enumerate()
                    .map(move |(idx, v)| apply_paths_to_row(v, idx, &seq_paths, cmd, &arg, span)),
                stream_span,
                signals.clone(),
            ),
            metadata,
        ))
    }
}

fn operate_sequence_value<C, A>(
    op: RowOp<C, A>,
    value: Value,
    val_span: Span,
    metadata: Option<PipelineMetadata>,
    column_paths: Vec<CellPath>,
    signals: &Signals,
) -> Result<PipelineData, ShellError>
where
    A: Send + Sync + 'static,
    C: Fn(&Value, &A, Span) -> Value + Send + Sync + 'static + Clone + Copy,
{
    match value {
        Value::List { vals, .. } => {
            let seq_paths = into_sequence_paths(column_paths);
            if let Err(oob_err) = check_row_bounds(&seq_paths, vals.len()) {
                for v in vals.iter() {
                    if let Value::Error { error, .. } = v {
                        return Err((**error).clone());
                    }
                }
                return Err(oob_err);
            }
            let arg = Arc::new(op.arg);
            let cmd = op.cmd;
            let span = op.span;
            Ok(PipelineData::list_stream(
                ListStream::new(
                    vals.into_iter().enumerate().map(move |(idx, v)| {
                        apply_paths_to_row(v, idx, &seq_paths, cmd, &arg, span)
                    }),
                    val_span,
                    signals.clone(),
                ),
                metadata,
            ))
        }
        Value::Range {
            val,
            signals: range_signals,
            ..
        } => {
            let seq_paths = into_sequence_paths(column_paths);
            let iter =
                val.into_range_iter(val_span, range_signals.unwrap_or_else(|| signals.clone()));
            operate_sequence_iter(op, iter, val_span, metadata, seq_paths, signals)
        }
        other => map_paths(
            op,
            PipelineData::value(other, metadata),
            column_paths,
            signals,
        ),
    }
}

/// A simple wrapper for `PipelineData::map` method.
///
/// In detail, for each elements, invoking relative `cmd` with `arg`.
///
/// If `arg` tell us that its cell path is not None, only map over data under these columns
/// (or targeted rows/indices when a path addresses a list or table row).
/// Else it will apply each column inside a table.
///
/// The validation of input element should be handle by `cmd` itself.
pub fn operate<C, A>(
    cmd: C,
    mut arg: A,
    input: PipelineData,
    span: Span,
    signals: &Signals,
) -> Result<PipelineData, ShellError>
where
    A: CmdArgument + Send + Sync + 'static,
    C: Fn(&Value, &A, Span) -> Value + Send + Sync + 'static + Clone + Copy,
{
    match arg.take_cell_paths() {
        None => input.map(
            move |v| {
                match v {
                    // Propagate errors inside the input
                    Value::Error { .. } => v,
                    _ => cmd(&v, &arg, span),
                }
            },
            signals,
        ),
        Some(column_paths) => {
            let op = RowOp { cmd, arg, span };
            if !has_sequence_row_path(&column_paths) {
                return map_paths(op, input, column_paths, signals);
            }

            match input {
                PipelineData::ListStream(stream, metadata) => {
                    let stream_span = stream.span();
                    let seq_paths = into_sequence_paths(column_paths);
                    operate_sequence_iter(
                        op,
                        stream.into_iter(),
                        stream_span,
                        metadata,
                        seq_paths,
                        signals,
                    )
                }
                PipelineData::Value(value, metadata) => {
                    let val_span = value.span();
                    let value = match value {
                        Value::Custom { ref val, .. } if val.is_iterable() => {
                            val.to_base_value(val_span)?
                        }
                        other => other,
                    };
                    operate_sequence_value(op, value, val_span, metadata, column_paths, signals)
                }
                other => map_paths(op, other, column_paths, signals),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{DataSource, Range, casing::Casing, record};
    use std::{
        ops::Bound,
        sync::atomic::{AtomicBool, Ordering},
    };

    fn upcase_or_double(v: &Value, _arg: &CellPathOnlyArgs, span: Span) -> Value {
        match v {
            Value::String { val, .. } => Value::string(val.to_uppercase(), span),
            Value::Int { val, .. } => Value::int(val * 2, span),
            other => Value::error(
                ShellError::TypeMismatch {
                    err_message: format!("unexpected {}", other.get_type()),
                    span: other.span(),
                },
                span,
            ),
        }
    }

    fn strip_first_char(v: &Value, _arg: &CellPathOnlyArgs, span: Span) -> Value {
        match v {
            Value::String { val, .. } => {
                let mut chars = val.chars();
                chars.next();
                Value::string(chars.as_str(), span)
            }
            other => Value::error(
                ShellError::TypeMismatch {
                    err_message: format!("unexpected {}", other.get_type()),
                    span: other.span(),
                },
                span,
            ),
        }
    }

    fn cell_path(members: Vec<PathMember>) -> CellPath {
        CellPath { members }
    }

    fn int_member(val: usize, optional: bool) -> PathMember {
        PathMember::test_int(val, optional)
    }

    fn str_member(val: &str, optional: bool) -> PathMember {
        PathMember::test_string(val, optional, Casing::Sensitive)
    }

    #[test]
    fn operate_row_index_on_scalar_list() {
        let input = PipelineData::value(
            Value::test_list(vec![Value::test_int(10), Value::test_int(20)]),
            None,
        );
        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(0, false)])]),
            input,
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("operate should succeed")
        .into_value(Span::test_data())
        .expect("into_value should succeed");

        assert_eq!(
            out,
            Value::test_list(vec![Value::test_int(20), Value::test_int(20)])
        );
    }

    #[test]
    fn operate_row_and_column_on_table() {
        let input = PipelineData::value(
            Value::test_list(vec![
                Value::test_record(record! { "name" => Value::test_string("a") }),
                Value::test_record(record! { "name" => Value::test_string("b") }),
            ]),
            None,
        );
        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![
                int_member(1, false),
                str_member("name", false),
            ])]),
            input,
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("operate should succeed")
        .into_value(Span::test_data())
        .expect("into_value should succeed");

        assert_eq!(
            out,
            Value::test_list(vec![
                Value::test_record(record! { "name" => Value::test_string("a") }),
                Value::test_record(record! { "name" => Value::test_string("B") }),
            ])
        );
    }

    #[test]
    fn operate_mixed_and_duplicate_paths_preserve_order() {
        let make_table = || {
            PipelineData::value(
                Value::test_list(vec![
                    Value::test_record(record! {
                        "a" => Value::test_string("abcd"),
                        "b" => Value::test_string("wxyz"),
                    }),
                    Value::test_record(record! {
                        "a" => Value::test_string("efgh"),
                        "b" => Value::test_string("mnop"),
                    }),
                ]),
                None,
            )
        };

        // `0.a b` and `0.a` duplicated -> row 0 `a` stripped twice, all `b` stripped once
        let out = operate(
            strip_first_char,
            CellPathOnlyArgs::from(vec![
                cell_path(vec![int_member(0, false), str_member("a", false)]),
                cell_path(vec![str_member("b", false)]),
                cell_path(vec![int_member(0, false), str_member("a", false)]),
            ]),
            make_table(),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("operate should succeed")
        .into_value(Span::test_data())
        .expect("into_value should succeed");

        assert_eq!(
            out,
            Value::test_list(vec![
                Value::test_record(record! {
                    "a" => Value::test_string("cd"),
                    "b" => Value::test_string("xyz"),
                }),
                Value::test_record(record! {
                    "a" => Value::test_string("efgh"),
                    "b" => Value::test_string("nop"),
                }),
            ])
        );

        // Duplicate row path `0 0` on scalar list
        let input = PipelineData::value(
            Value::test_list(vec![Value::test_string("abcd"), Value::test_string("efgh")]),
            None,
        );
        let out = operate(
            strip_first_char,
            CellPathOnlyArgs::from(vec![
                cell_path(vec![int_member(0, false)]),
                cell_path(vec![int_member(0, false)]),
            ]),
            input,
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("operate should succeed")
        .into_value(Span::test_data())
        .expect("into_value should succeed");

        assert_eq!(
            out,
            Value::test_list(vec![Value::test_string("cd"), Value::test_string("efgh")])
        );
    }

    #[test]
    fn operate_list_stream_stays_lazy_past_max_row() {
        let pulled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pulled_clone = pulled.clone();
        let stream = ListStream::new(
            (0i64..).map(move |n| {
                pulled_clone.fetch_add(1, Ordering::SeqCst);
                Value::test_int(n + 1)
            }),
            Span::test_data(),
            Signals::empty(),
        );
        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(1, false)])]),
            PipelineData::list_stream(stream, None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("operate should succeed");

        // Only rows 0 and 1 should have been pulled eagerly.
        assert_eq!(pulled.load(Ordering::SeqCst), 2);

        let first_four: Vec<Value> = out.into_iter().take(4).collect();
        assert_eq!(
            first_four,
            vec![
                Value::test_int(1),
                Value::test_int(4),
                Value::test_int(3),
                Value::test_int(4),
            ]
        );
        assert_eq!(pulled.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn operate_optional_row_on_infinite_stream_does_not_pull_eagerly() {
        let pulled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pulled_clone = pulled.clone();
        let stream = ListStream::new(
            (0i64..).map(move |n| {
                pulled_clone.fetch_add(1, Ordering::SeqCst);
                Value::test_int(n)
            }),
            Span::test_data(),
            Signals::empty(),
        );
        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(1_000_000, true)])]),
            PipelineData::list_stream(stream, None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("operate should succeed");

        assert_eq!(pulled.load(Ordering::SeqCst), 0);
        let first_two: Vec<Value> = out.into_iter().take(2).collect();
        assert_eq!(first_two, vec![Value::test_int(0), Value::test_int(1)]);
        assert_eq!(pulled.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn operate_range_bounded_and_unbounded() {
        let bounded = PipelineData::value(
            Value::test_range(Range::new_int(1, None, Bound::Included(3))),
            None,
        );
        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(1, false)])]),
            bounded,
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("operate should succeed")
        .into_value(Span::test_data())
        .expect("into_value should succeed");
        assert_eq!(
            out,
            Value::test_list(vec![
                Value::test_int(1),
                Value::test_int(4),
                Value::test_int(3),
            ])
        );

        let unbounded = PipelineData::value(
            Value::test_range(Range::new_int(1, None, Bound::Unbounded)),
            None,
        );
        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(2, false)])]),
            unbounded,
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("operate should succeed");
        let first_four: Vec<Value> = out.into_iter().take(4).collect();
        assert_eq!(
            first_four,
            vec![
                Value::test_int(1),
                Value::test_int(2),
                Value::test_int(6),
                Value::test_int(4),
            ]
        );
    }

    #[test]
    fn operate_oob_and_optional_errors() {
        // Empty list, non-optional -> AccessEmptyContent
        let err = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(0, false)])]),
            PipelineData::value(Value::test_list(vec![]), None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect_err("empty list should error");
        assert!(matches!(err, ShellError::AccessEmptyContent { .. }));

        // Empty list, optional -> empty list
        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(0, true)])]),
            PipelineData::value(Value::test_list(vec![]), None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("optional empty list should succeed")
        .into_value(Span::test_data())
        .expect("into_value should succeed");
        assert_eq!(out, Value::test_list(vec![]));

        // Non-empty list, non-optional OOB -> AccessBeyondEnd
        let err = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(5, false)])]),
            PipelineData::value(Value::test_list(vec![Value::test_int(1)]), None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect_err("oob list should error");
        assert!(matches!(
            err,
            ShellError::AccessBeyondEnd { max_idx: 0, .. }
        ));

        // Non-empty list, optional OOB -> unchanged
        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(5, true)])]),
            PipelineData::value(Value::test_list(vec![Value::test_int(1)]), None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("optional oob list should succeed")
        .into_value(Span::test_data())
        .expect("into_value should succeed");
        assert_eq!(out, Value::test_list(vec![Value::test_int(1)]));

        // ListStream OOB -> AccessBeyondEnd
        let stream = ListStream::new(
            vec![Value::test_int(1)].into_iter(),
            Span::test_data(),
            Signals::empty(),
        );
        let err = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(5, false)])]),
            PipelineData::list_stream(stream, None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect_err("oob stream should error");
        assert!(matches!(
            err,
            ShellError::AccessBeyondEnd { max_idx: 0, .. }
        ));

        // Empty ListStream -> AccessEmptyContent
        let stream = ListStream::new(std::iter::empty(), Span::test_data(), Signals::empty());
        let err = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(0, false)])]),
            PipelineData::list_stream(stream, None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect_err("empty stream should error");
        assert!(matches!(err, ShellError::AccessEmptyContent { .. }));
    }

    #[test]
    fn operate_preserves_metadata_and_handles_record_and_errors() {
        let meta = Some(PipelineMetadata {
            data_source: DataSource::FilePath("test.nu".into()),
            content_type: Some("text/plain".into()),
            ..Default::default()
        });

        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(0, false)])]),
            PipelineData::value(Value::test_list(vec![Value::test_int(3)]), meta.clone()),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("operate should succeed");
        assert_eq!(out.metadata_ref(), meta.as_ref());

        // ListStream also preserves metadata.
        let stream = ListStream::new(
            vec![Value::test_int(3)].into_iter(),
            Span::test_data(),
            Signals::empty(),
        );
        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(0, false)])]),
            PipelineData::list_stream(stream, meta.clone()),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("operate on ListStream should succeed");
        assert_eq!(out.metadata_ref(), meta.as_ref());

        // Record with `a.0` must NOT be reordered as a sequence row path.
        let rec = Value::test_record(record! {
            "a" => Value::test_list(vec![Value::test_int(1), Value::test_int(2)]),
        });
        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![
                str_member("a", false),
                int_member(0, false),
            ])]),
            PipelineData::value(rec, meta.clone()),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("record a.0 should succeed");
        assert_eq!(out.metadata_ref(), meta.as_ref());
        assert_eq!(
            out.into_value(Span::test_data())
                .expect("into_value should succeed"),
            Value::test_record(record! {
                "a" => Value::test_list(vec![Value::test_int(2), Value::test_int(2)]),
            })
        );

        // Value::Error inside a stream is propagated rather than overwritten or lost.
        let boom = ShellError::NushellFailed { msg: "boom".into() };
        let stream = ListStream::new(
            vec![
                Value::error(boom.clone(), Span::test_data()),
                Value::test_int(2),
            ]
            .into_iter(),
            Span::test_data(),
            Signals::empty(),
        );
        let err = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(0, false)])]),
            PipelineData::list_stream(stream, None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("stream returns in-band error")
        .into_value(Span::test_data())
        .expect_err("error item should surface");
        assert!(matches!(err, ShellError::NushellFailed { ref msg } if msg == "boom"));

        // Value::Error on a non-targeted row is preserved in the output stream.
        let stream = ListStream::new(
            vec![
                Value::error(boom.clone(), Span::test_data()),
                Value::test_int(2),
            ]
            .into_iter(),
            Span::test_data(),
            Signals::empty(),
        );
        let err = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(1, false)])]),
            PipelineData::list_stream(stream, None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("stream returns in-band error")
        .into_value(Span::test_data())
        .expect_err("non-targeted error item should surface");
        assert!(matches!(err, ShellError::NushellFailed { ref msg } if msg == "boom"));

        // Value::Error in a short stream ending before OOB target surfaces the error.
        let stream = ListStream::new(
            vec![Value::error(boom.clone(), Span::test_data())].into_iter(),
            Span::test_data(),
            Signals::empty(),
        );
        let err = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(5, false)])]),
            PipelineData::list_stream(stream, None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect_err("error item should surface before OOB");
        assert!(matches!(err, ShellError::NushellFailed { ref msg } if msg == "boom"));

        // Top-level Value::Error surfaces as Err.
        let err = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(0, false)])]),
            PipelineData::value(Value::error(boom, Span::test_data()), None),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect_err("top-level Value::Error should error");
        assert!(matches!(err, ShellError::NushellFailed { ref msg } if msg == "boom"));

        // Empty pipeline remains empty.
        let out = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(0, false)])]),
            PipelineData::empty(),
            Span::test_data(),
            &Signals::empty(),
        )
        .expect("empty pipeline should succeed");
        assert!(matches!(out, PipelineData::Empty));
    }

    #[test]
    fn operate_checks_interrupt_during_eager_stream_scan() {
        let interrupted = Signals::new(Arc::new(AtomicBool::new(true)));
        let stream = ListStream::new(
            (0i64..).map(Value::test_int),
            Span::test_data(),
            interrupted.clone(),
        );
        let err = operate(
            upcase_or_double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(5, false)])]),
            PipelineData::list_stream(stream, None),
            Span::test_data(),
            &interrupted,
        )
        .expect_err("interrupted scan should error");
        assert!(matches!(err, ShellError::Interrupted { .. }));
    }
}
