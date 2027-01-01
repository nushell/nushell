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
    column_paths
        .iter()
        .any(|path| matches!(path.members.first(), Some(PathMember::Int { .. })))
}

fn into_sequence_paths(column_paths: Vec<CellPath>) -> Vec<SequencePath> {
    column_paths
        .into_iter()
        .map(|path| match path.members.split_first() {
            Some((
                &PathMember::Int {
                    val,
                    span,
                    optional,
                },
                rest,
            )) => SequencePath::Row {
                index: val,
                span,
                optional,
                rest: rest.to_vec(),
            },
            _ => SequencePath::PerRow(path.members),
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
    for path in paths {
        let members = match path {
            SequencePath::Row { index, rest, .. } if *index == row_idx => rest,
            SequencePath::Row { .. } => continue,
            SequencePath::PerRow(members) => members,
        };
        if let Err(error) = update_value_cell_path(&mut v, members, cmd, arg, span) {
            return Value::error(error, span);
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

    let arg = Arc::new(op.arg);
    let cmd = op.cmd;
    let span = op.span;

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
                    match value {
                        Value::List { vals, .. } => operate_sequence_iter(
                            op,
                            vals.into_iter(),
                            val_span,
                            metadata,
                            into_sequence_paths(column_paths),
                            signals,
                        ),
                        Value::Range {
                            val,
                            signals: range_signals,
                            ..
                        } => {
                            let iter = val.into_range_iter(
                                val_span,
                                range_signals.unwrap_or_else(|| signals.clone()),
                            );
                            operate_sequence_iter(
                                op,
                                iter,
                                val_span,
                                metadata,
                                into_sequence_paths(column_paths),
                                signals,
                            )
                        }
                        other => map_paths(
                            op,
                            PipelineData::value(other, metadata),
                            column_paths,
                            signals,
                        ),
                    }
                }
                other => map_paths(op, other, column_paths, signals),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::DataSource;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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

    fn cell_path(members: Vec<PathMember>) -> CellPath {
        CellPath { members }
    }

    fn int_member(val: usize, optional: bool) -> PathMember {
        PathMember::test_int(val, optional)
    }

    #[test]
    fn operate_list_stream_stays_lazy_past_max_row() {
        let pulled = Arc::new(AtomicUsize::new(0));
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
        let pulled = Arc::new(AtomicUsize::new(0));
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
    fn operate_preserves_metadata() {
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
