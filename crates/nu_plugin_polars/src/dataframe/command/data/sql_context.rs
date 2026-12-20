use crate::dataframe::command::data::sql_expr::parse_sql_expr;
use polars::error::{ErrString, PolarsError};
use polars::prelude::{DataFrame, DataType, IntoLazy, LazyFrame, col};
use sqlparser::ast::{
    Expr as SqlExpr, GroupByExpr, LimitClause, Select, SelectItem, SetExpr, Statement, TableFactor,
    Value as SQLValue, ValueWithSpan,
};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;
use std::collections::HashMap;

#[derive(Default)]
pub struct SQLContext {
    table_map: HashMap<String, LazyFrame>,
    dialect: GenericDialect,
}

impl SQLContext {
    pub fn new() -> Self {
        Self {
            table_map: HashMap::new(),
            dialect: GenericDialect,
        }
    }

    pub fn register(&mut self, name: &str, df: &DataFrame) {
        self.table_map.insert(name.to_owned(), df.clone().lazy());
    }

    fn execute_select(&self, select_stmt: &Select) -> Result<LazyFrame, PolarsError> {
        // Determine involved dataframe
        // Implicit join require some more work in query parsers, Explicit join are preferred for now.
        let tbl = select_stmt.from.first().ok_or_else(|| {
            PolarsError::ComputeError(ErrString::from("No table found in select statement"))
        })?;
        let mut alias_map = HashMap::new();
        let tbl_name = match &tbl.relation {
            TableFactor::Table { name, alias, .. } => {
                let tbl_name = match name.0.first().ok_or_else(|| {
                    PolarsError::ComputeError(ErrString::from("No table found in select statement"))
                })? {
                    sqlparser::ast::ObjectNamePart::Identifier(ident) => ident.value.clone(),
                    sqlparser::ast::ObjectNamePart::Function(function) => {
                        function.name.value.clone()
                    }
                };

                if self.table_map.contains_key(&tbl_name) {
                    if let Some(alias) = alias {
                        alias_map.insert(alias.name.value.clone(), tbl_name.to_owned());
                    };
                    tbl_name
                } else {
                    return Err(PolarsError::ComputeError(
                        format!("Table name {tbl_name} was not found").into(),
                    ));
                }
            }
            // Support bare table, optional with alias for now
            _ => return Err(PolarsError::ComputeError("Not implemented".into())),
        };
        let df = &self.table_map[&tbl_name];
        let mut raw_projection_before_alias: HashMap<String, usize> = HashMap::new();
        let mut contain_wildcard = false;
        // Filter Expression
        let df = match select_stmt.selection.as_ref() {
            Some(expr) => {
                let filter_expression = parse_sql_expr(expr)?;
                df.clone().filter(filter_expression)
            }
            None => df.clone(),
        };
        // Column Projections
        let projection = select_stmt
            .projection
            .iter()
            .enumerate()
            .map(|(i, select_item)| {
                Ok(match select_item {
                    SelectItem::UnnamedExpr(expr) => {
                        let expr = parse_sql_expr(expr)?;
                        raw_projection_before_alias.insert(format!("{expr:?}"), i);
                        expr
                    }
                    SelectItem::ExprWithAlias { expr, alias } => {
                        let expr = parse_sql_expr(expr)?;
                        raw_projection_before_alias.insert(format!("{expr:?}"), i);
                        expr.alias(&alias.value)
                    }
                    SelectItem::QualifiedWildcard(_, _) | SelectItem::Wildcard(_) => {
                        contain_wildcard = true;
                        col("*")
                    }
                })
            })
            .collect::<Result<Vec<_>, PolarsError>>()?;
        // Check for group by
        // After projection since there might be number.
        // Keep the select-list position for ordinal keys, including aliased expressions.
        let (group_by, ordinal_positions): (Vec<_>, Vec<_>) = match &select_stmt.group_by {
                GroupByExpr::All(_) =>
                  Err(
                      PolarsError::ComputeError("Group-By Error: Only positive number or expression are supported, not all".into())
                  )?,
                GroupByExpr::Expressions(expressions, _) => expressions
            }
            .iter()
            .map(
                |e|match e {
                  SqlExpr::Value(ValueWithSpan { value: SQLValue::Number(idx, _), ..}) => {
                    let idx = match idx.parse::<usize>() {
                        Ok(0)| Err(_) => Err(
                        PolarsError::ComputeError(
                            format!("Group-By Error: Only positive number or expression are supported, got {idx}").into()
                        )),
                        Ok(idx) => Ok(idx)
                    }?;
                    let pos = idx - 1;
                    projection.get(pos).cloned().ok_or_else(|| {
                        PolarsError::ComputeError(
                            format!(
                                "Group-By Error: ordinal {idx} exceeds the {} projection column(s)",
                                projection.len()
                            )
                            .into(),
                        )
                    }).map(|expr| (expr, Some(pos)))
                  }
                  SqlExpr::Value(_) => Err(
                      PolarsError::ComputeError("Group-By Error: Only positive number or expression are supported".into())
                  ),
                  _ => parse_sql_expr(e).map(|expr| (expr, None))
                }
            )
            .collect::<Result<Vec<_>, PolarsError>>()?.into_iter().unzip();

        let df = if group_by.is_empty() {
            df.select(projection)
        } else {
            // check groupby and projection due to difference between SQL and polars
            // Return error on wild card, shouldn't process this
            if contain_wildcard {
                return Err(PolarsError::ComputeError(
                    "Group-By Error: Can't process wildcard in group-by".into(),
                ));
            }
            // Default polars group by will have group by columns at the front
            // need some container to contain position of group by columns and its position
            // at the final agg projection, check the schema for the existence of group by column
            // and its projections columns, keeping the original index
            // Group-by expressions that match a projection expression by name are
            // excluded from the aggregate list. Ordinal group-by expressions are
            // aliases of select-list items, so their positions are tracked directly.
            let (exclude_expr, groupby_pos): (Vec<_>, Vec<_>) = group_by
                .iter()
                .zip(ordinal_positions)
                .enumerate()
                .filter_map(|(gb_p, (expr, position))| {
                    position
                        .or_else(|| {
                            raw_projection_before_alias
                                .get(&format!("{expr:?}"))
                                .copied()
                        })
                        .map(|proj_p| (proj_p, (proj_p, gb_p)))
                })
                .unzip();
            let (agg_projection, agg_proj_pos): (Vec<_>, Vec<_>) = projection
                .iter()
                .enumerate()
                .filter(|(i, _)| !exclude_expr.contains(i))
                .enumerate()
                .map(|(agg_pj, (proj_p, expr))| (expr.clone(), (proj_p, agg_pj + group_by.len())))
                .unzip();
            let agg_df = df.group_by(group_by).agg(agg_projection);
            let mut final_proj_pos = groupby_pos
                .into_iter()
                .chain(agg_proj_pos)
                .collect::<Vec<_>>();

            final_proj_pos.sort_by_key(|(proj_p, _)| *proj_p);
            let final_proj = final_proj_pos
                .into_iter()
                .map(|(_, shm_p)| {
                    col(agg_df
                        .clone()
                        // FIXME: had to do this mess to get get_index to work, not sure why. need help
                        .collect()
                        .unwrap_or_default()
                        .schema()
                        .get_at_index(shm_p)
                        .unwrap_or((&"".into(), &DataType::Null))
                        .0
                        .clone())
                })
                .collect::<Vec<_>>();
            agg_df.select(final_proj)
        };
        Ok(df)
    }

    pub fn execute(&self, query: &str) -> Result<LazyFrame, PolarsError> {
        let ast = Parser::parse_sql(&self.dialect, query)
            .map_err(|e| PolarsError::ComputeError(format!("{e:?}").into()))?;
        if ast.len() != 1 {
            Err(PolarsError::ComputeError(
                "One and only one statement at a time please".into(),
            ))
        } else {
            let ast = ast
                .first()
                .ok_or_else(|| PolarsError::ComputeError(ErrString::from("No statement found")))?;
            Ok(match ast {
                Statement::Query(query) => {
                    let rs = match &*query.body {
                        SetExpr::Select(select_stmt) => self.execute_select(select_stmt)?,
                        _ => {
                            return Err(PolarsError::ComputeError(
                                "INSERT, UPDATE is not supported for polars".into(),
                            ));
                        }
                    };
                    match &query.limit_clause {
                        Some(LimitClause::LimitOffset {
                            limit:
                                Some(SqlExpr::Value(ValueWithSpan {
                                    value: SQLValue::Number(nrow, _),
                                    ..
                                })),
                            offset: None,
                            limit_by,
                        }) if limit_by.is_empty() => {
                            let nrow = nrow.parse().map_err(|err| {
                                PolarsError::ComputeError(
                                    format!("Conversion Error: {err:?}").into(),
                                )
                            })?;
                            rs.limit(nrow)
                        }
                        None => rs,
                        _ => {
                            return Err(PolarsError::ComputeError(
                                "Only support number argument to LIMIT clause".into(),
                            ));
                        }
                    }
                }
                _ => {
                    return Err(PolarsError::ComputeError(
                        format!("Statement type {ast:?} is not supported").into(),
                    ));
                }
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polars::df;

    fn context() -> SQLContext {
        let df = df!("a" => [1i64, 1, 2], "b" => [1i64, 2, 4]).unwrap();
        let mut ctx = SQLContext::new();
        ctx.register("df", &df);
        ctx
    }

    fn column_values(out: &DataFrame, name: &str) -> Vec<i64> {
        out.column(name)
            .unwrap()
            .as_materialized_series()
            .i64()
            .unwrap()
            .into_no_null_iter()
            .collect()
    }

    #[test]
    fn group_by_ordinal_uses_first_projection_column() {
        let out = context()
            .execute("select a, sum(b) as s from df group by 1")
            .unwrap()
            .collect()
            .unwrap()
            .sort(["a"], Default::default())
            .unwrap();
        assert_eq!(
            out.get_column_names()
                .into_iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>(),
            ["a", "s"]
        );
        assert_eq!(out.height(), 2);
        assert_eq!(column_values(&out, "a"), [1, 2]);
        assert_eq!(column_values(&out, "s"), [3, 4]);
    }

    #[test]
    fn group_by_ordinal_preserves_first_column_alias() {
        let out = context()
            .execute("select a as k, sum(b) as s from df group by 1")
            .unwrap()
            .collect()
            .unwrap()
            .sort(["k"], Default::default())
            .unwrap();
        assert_eq!(
            out.get_column_names()
                .into_iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>(),
            ["k", "s"]
        );
        assert_eq!(out.height(), 2);
        assert_eq!(column_values(&out, "k"), [1, 2]);
        assert_eq!(column_values(&out, "s"), [3, 4]);
    }

    #[test]
    fn group_by_ordinal_with_non_first_position() {
        let out = context()
            .execute("select sum(b) as s, a as k from df group by 2")
            .unwrap()
            .collect()
            .unwrap()
            .sort(["k"], Default::default())
            .unwrap();
        assert_eq!(
            out.get_column_names()
                .into_iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>(),
            ["s", "k"]
        );
        assert_eq!(out.height(), 2);
        assert_eq!(column_values(&out, "k"), [1, 2]);
        assert_eq!(column_values(&out, "s"), [3, 4]);
    }

    #[test]
    fn group_by_ordinal_with_single_projection_does_not_panic() {
        let out = context()
            .execute("select a from df group by 1")
            .unwrap()
            .collect()
            .unwrap()
            .sort(["a"], Default::default())
            .unwrap();
        assert_eq!(
            out.get_column_names()
                .into_iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>(),
            ["a"]
        );
        assert_eq!(column_values(&out, "a"), [1, 2]);
    }

    #[test]
    fn group_by_expression_still_groups_and_aggregates() {
        let out = context()
            .execute("select a, sum(b) as s from df group by a")
            .unwrap()
            .collect()
            .unwrap()
            .sort(["a"], Default::default())
            .unwrap();
        assert_eq!(
            out.get_column_names()
                .into_iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>(),
            ["a", "s"]
        );
        assert_eq!(column_values(&out, "a"), [1, 2]);
        assert_eq!(column_values(&out, "s"), [3, 4]);
    }

    #[test]
    fn group_by_ordinal_out_of_range_returns_error() {
        let result = context().execute("select a from df group by 3");
        assert!(matches!(result, Err(PolarsError::ComputeError(_))));
    }

    #[test]
    fn group_by_zero_ordinal_returns_error() {
        let result = context().execute("select a from df group by 0");
        assert!(matches!(result, Err(PolarsError::ComputeError(_))));
    }
}
