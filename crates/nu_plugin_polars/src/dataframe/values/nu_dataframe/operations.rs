use nu_protocol::shell_error::generic::GenericError;
use nu_protocol::{ShellError, Span, Spanned, Value, ast::Operator};
use polars::prelude::{Column as PolarsColumn, DataFrame};
use std::collections::HashSet;

use crate::PolarsPlugin;
use crate::values::CustomValueSupport;

use super::between_values::{
    between_dataframes, compute_between_series, compute_series_single_value,
};

use super::NuDataFrame;

pub enum Axis {
    Row,
    Column,
}

impl NuDataFrame {
    pub fn compute_with_value(
        &self,
        plugin: &PolarsPlugin,
        lhs_span: Span,
        operator: Operator,
        op_span: Span,
        right: &Value,
    ) -> Result<NuDataFrame, ShellError> {
        let rhs_span = right.span();
        match right {
            Value::Custom { .. } => {
                let rhs = NuDataFrame::try_from_value_coerce(plugin, right, rhs_span)?;

                match (self.is_series(), rhs.is_series()) {
                    (true, true) => {
                        let lhs = &self
                            .as_series(lhs_span)
                            .expect("Already checked that is a series");
                        let rhs = &rhs
                            .as_series(rhs_span)
                            .expect("Already checked that is a series");

                        if lhs.dtype() != rhs.dtype() {
                            return Err(ShellError::IncompatibleParameters {
                                left_message: format!("datatype {}", lhs.dtype()),
                                left_span: lhs_span,
                                right_message: format!("datatype {}", lhs.dtype()),
                                right_span: rhs_span,
                            });
                        }

                        if lhs.len() != rhs.len() {
                            return Err(ShellError::IncompatibleParameters {
                                left_message: format!("len {}", lhs.len()),
                                left_span: lhs_span,
                                right_message: format!("len {}", rhs.len()),
                                right_span: rhs_span,
                            });
                        }

                        let op = Spanned {
                            item: operator,
                            span: op_span,
                        };

                        compute_between_series(
                            op,
                            &NuDataFrame::default().into_value(lhs_span),
                            lhs,
                            right,
                            rhs,
                        )
                    }
                    _ => {
                        if self.df.height() != rhs.df.height() {
                            return Err(ShellError::IncompatibleParameters {
                                left_message: format!("rows {}", self.df.height()),
                                left_span: lhs_span,
                                right_message: format!("rows {}", rhs.df.height()),
                                right_span: rhs_span,
                            });
                        }

                        let op = Spanned {
                            item: operator,
                            span: op_span,
                        };

                        between_dataframes(
                            op,
                            &NuDataFrame::default().into_value(lhs_span),
                            self,
                            right,
                            &rhs,
                        )
                    }
                }
            }
            _ => {
                let op = Spanned {
                    item: operator,
                    span: op_span,
                };

                compute_series_single_value(
                    op,
                    &NuDataFrame::default().into_value(lhs_span),
                    self,
                    right,
                )
            }
        }
    }

    pub fn append_df(
        &self,
        other: &NuDataFrame,
        axis: Axis,
        span: Span,
    ) -> Result<NuDataFrame, ShellError> {
        match axis {
            Axis::Row => {
                // Reserve every original name so a generated name never takes one.
                let mut columns: HashSet<String> = self
                    .df
                    .get_column_names()
                    .into_iter()
                    .chain(other.df.get_column_names())
                    .map(|name| name.to_string())
                    .collect();

                let new_cols = self
                    .df
                    .columns()
                    .iter()
                    .cloned()
                    .chain(other.df.columns().iter().map(|s| {
                        let mut series = s.clone();
                        if self.df.get_column_index(s.name()).is_some() {
                            let mut name = format!("{}_x", s.name());
                            while !columns.insert(name.clone()) {
                                name.push_str("_x");
                            }
                            series.rename(name.into());
                        }
                        series
                    }))
                    .collect::<Vec<PolarsColumn>>();

                let df_new = DataFrame::new_infer_height(new_cols).map_err(|e| {
                    ShellError::Generic(GenericError::new(
                        "Error creating dataframe",
                        e.to_string(),
                        span,
                    ))
                })?;

                Ok(NuDataFrame::new(false, df_new))
            }
            Axis::Column => {
                if self.df.width() != other.df.width() {
                    return Err(ShellError::IncompatibleParametersSingle {
                        msg: "Dataframes with different number of columns".into(),
                        span,
                    });
                }

                if !self
                    .df
                    .get_column_names()
                    .iter()
                    .all(|col| other.df.get_column_names().contains(col))
                {
                    return Err(ShellError::IncompatibleParametersSingle {
                        msg: "Dataframes with different columns names".into(),
                        span,
                    });
                }

                let new_cols = self
                    .df
                    .columns()
                    .iter()
                    .map(|s| {
                        let other_col = other
                            .df
                            .column(s.name())
                            .expect("Already checked that dataframes have same columns");

                        let mut tmp = s.clone();
                        let res = tmp.append(other_col);

                        match res {
                            Ok(s) => Ok(s.clone()),
                            Err(e) => Err(ShellError::Generic(GenericError::new(
                                "Error appending dataframe",
                                format!("Unable to append: {e}"),
                                span,
                            ))),
                        }
                    })
                    .collect::<Result<Vec<PolarsColumn>, ShellError>>()?;

                let df_new = DataFrame::new_infer_height(new_cols).map_err(|e| {
                    ShellError::Generic(GenericError::new(
                        "Error appending dataframe",
                        format!("Unable to append dataframes: {e}"),
                        span,
                    ))
                })?;

                Ok(NuDataFrame::new(false, df_new))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::values::Column;

    #[test]
    fn append_df_row_generates_unique_column_names() -> Result<(), ShellError> {
        let span = Span::test_data();
        let left = NuDataFrame::try_from_columns(
            vec![
                Column::new("a", vec![Value::test_int(1), Value::test_int(3)]),
                Column::new("a_x", vec![Value::test_int(5), Value::test_int(6)]),
            ],
            None,
            span,
        )?;
        let right = NuDataFrame::try_from_columns(
            vec![Column::new(
                "a",
                vec![Value::test_int(2), Value::test_int(4)],
            )],
            None,
            span,
        )?;

        let res = left.append_df(&right, Axis::Row, span)?;

        let names = res
            .as_ref()
            .get_column_names()
            .iter()
            .map(|name| name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["a", "a_x", "a_x_x"]);

        let columns = res.columns(span)?;
        assert_eq!(columns.len(), 3);
        assert_eq!(columns[0].name().as_str(), "a");
        assert_eq!(*columns[0], vec![Value::test_int(1), Value::test_int(3)]);
        assert_eq!(columns[1].name().as_str(), "a_x");
        assert_eq!(*columns[1], vec![Value::test_int(5), Value::test_int(6)]);
        assert_eq!(columns[2].name().as_str(), "a_x_x");
        assert_eq!(*columns[2], vec![Value::test_int(2), Value::test_int(4)]);

        Ok(())
    }
    #[test]
    fn append_df_row_preserves_right_frame_column_names() -> Result<(), ShellError> {
        let span = Span::test_data();
        let left = NuDataFrame::try_from_columns(
            vec![Column::new(
                "a",
                vec![Value::test_int(1), Value::test_int(3)],
            )],
            None,
            span,
        )?;
        let right = NuDataFrame::try_from_columns(
            vec![
                Column::new("a", vec![Value::test_int(2), Value::test_int(4)]),
                Column::new("a_x", vec![Value::test_int(5), Value::test_int(6)]),
                Column::new("a_x_x", vec![Value::test_int(7), Value::test_int(8)]),
            ],
            None,
            span,
        )?;

        let res = left.append_df(&right, Axis::Row, span)?;

        let names = res
            .as_ref()
            .get_column_names()
            .iter()
            .map(|name| name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["a", "a_x_x_x", "a_x", "a_x_x"]);

        let columns = res.columns(span)?;
        assert_eq!(columns[0].name().as_str(), "a");
        assert_eq!(*columns[0], vec![Value::test_int(1), Value::test_int(3)]);
        assert_eq!(columns[1].name().as_str(), "a_x_x_x");
        assert_eq!(*columns[1], vec![Value::test_int(2), Value::test_int(4)]);
        assert_eq!(columns[2].name().as_str(), "a_x");
        assert_eq!(*columns[2], vec![Value::test_int(5), Value::test_int(6)]);
        assert_eq!(columns[3].name().as_str(), "a_x_x");
        assert_eq!(*columns[3], vec![Value::test_int(7), Value::test_int(8)]);

        Ok(())
    }
}
