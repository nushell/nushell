use nu_protocol::{
    ListStream, PipelineData, ShellError, Signals, Span, Value,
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

/// Runs `cmd` on the rows of a list, range or stream. A path that starts with a row number
/// changes only that row, and the other paths change every row. The rows up to the highest one
/// a path requires are read first, so a missing row is an error before any output.
fn operate_sequence<C, A>(
    cmd: C,
    arg: Arc<A>,
    span: Span,
    input: PipelineData,
    paths: Vec<CellPath>,
    signals: &Signals,
) -> Result<PipelineData, ShellError>
where
    A: Send + Sync + 'static,
    C: Fn(&Value, &A, Span) -> Value + Send + Sync + 'static + Clone + Copy,
{
    let stream_span = input.span().unwrap_or(span);
    let metadata = input.metadata_ref().cloned();
    let mut iter = input.into_iter();

    let max_required_row = paths
        .iter()
        .filter_map(|path| match path.members.first() {
            Some(&PathMember::Int {
                val,
                span,
                optional: false,
            }) => Some((val, span)),
            _ => None,
        })
        .max_by_key(|&(val, _)| val);

    let mut pre_elems: Vec<Value> = Vec::new();
    if let Some((max_req, max_span)) = max_required_row {
        // Cap pre-allocation so a huge out-of-bounds index on a short stream cannot OOM.
        pre_elems.reserve(max_req.saturating_add(1).min(1024));
        for _ in 0..=max_req {
            signals.check(&span)?;
            let Some(v) = iter.next() else {
                signals.check(&span)?;
                // The input ended before `max_req`. Surface any error item read so far, then
                // report the missing row.
                let len = pre_elems.len();
                for v in pre_elems {
                    v.unwrap_error()?;
                }
                return Err(match len.checked_sub(1) {
                    Some(max_idx) => ShellError::AccessBeyondEnd {
                        max_idx,
                        span: max_span,
                    },
                    None => ShellError::AccessEmptyContent { span: max_span },
                });
            };
            pre_elems.push(v);
        }
    }

    Ok(PipelineData::list_stream(
        ListStream::new(
            pre_elems
                .into_iter()
                .chain(iter)
                .enumerate()
                .map(move |(idx, mut v)| {
                    for path in &paths {
                        let members = match path.members.split_first() {
                            Some((&PathMember::Int { val, .. }, rest)) if val == idx => rest,
                            Some((PathMember::Int { .. }, _)) => continue,
                            _ => &path.members[..],
                        };
                        if let Err(error) = update_value_cell_path(&mut v, members, cmd, &arg, span)
                        {
                            return Value::error(error, span);
                        }
                    }
                    v
                }),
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
            let arg = Arc::new(arg);
            let is_sequence = match &input {
                PipelineData::ListStream(..)
                | PipelineData::Value(Value::List { .. } | Value::Range { .. }, _) => true,
                PipelineData::Value(Value::Custom { val, .. }, _) => val.is_iterable(),
                _ => false,
            };
            if is_sequence
                && column_paths
                    .iter()
                    .any(|path| matches!(path.members.first(), Some(PathMember::Int { .. })))
            {
                return operate_sequence(cmd, arg, span, input, column_paths, signals);
            }
            input.map(
                move |mut v| {
                    for path in &column_paths {
                        if let Err(error) =
                            update_value_cell_path(&mut v, &path.members, cmd, &arg, span)
                        {
                            return Value::error(error, span);
                        }
                    }
                    v
                },
                signals,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{DataSource, PipelineMetadata};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn double(v: &Value, _arg: &CellPathOnlyArgs, span: Span) -> Value {
        Value::int(v.as_int().expect("int input") * 2, span)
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
            double,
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
            double,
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
            double,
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
            double,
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
            double,
            CellPathOnlyArgs::from(vec![cell_path(vec![int_member(5, false)])]),
            PipelineData::list_stream(stream, None),
            Span::test_data(),
            &interrupted,
        )
        .expect_err("interrupted scan should error");
        assert!(matches!(err, ShellError::Interrupted { .. }));
    }
}
