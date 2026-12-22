use std::ops::ControlFlow;

use crate::engine::StateWorkingSet;

use super::{Block, Expr, Expression, ListItem, PipelineRedirection, RecordItem};

/// How a child [`Expression`] sits inside its parent AST node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Element `element` of pipeline `pipeline` inside a [`Block`].
    Pipeline { pipeline: usize, element: usize },
    /// Target expression of a pipeline redirection.
    Redirection,
    /// Expression inside a [`Block`], [`Expr::Closure`], [`Expr::RowCondition`], or [`Expr::Subexpression`].
    BlockBody,
    /// Argument `index` of an internal [`Expr::Call`].
    CallArg(usize),
    /// Head expression of an [`Expr::ExternalCall`].
    ExternalHead,
    /// Argument `index` of an [`Expr::ExternalCall`].
    ExternalArg(usize),
    /// Operand of a unary operator or `Collect`.
    Unary,
    /// Left-hand side of a binary operator.
    BinaryLhs,
    /// Operator expression of a binary operator.
    BinaryOp,
    /// Right-hand side of a binary operator.
    BinaryRhs,
    /// Bound of a range expression (`from`, `next`, or `to`).
    Range,
    /// Item `index` of a list literal.
    ListItem(usize),
    /// Key of pair `index` in a record literal.
    RecordKey(usize),
    /// Value of pair `index` in a record literal.
    RecordVal(usize),
    /// Spread expression at item `index` of a record literal.
    RecordSpread(usize),
    /// Column header `index` of a table literal.
    TableCol(usize),
    /// Cell `(row, col)` of a table literal.
    TableCell { row: usize, col: usize },
    /// Guard expression of match arm `arm`.
    MatchGuard(usize),
    /// Body expression of match arm `arm`.
    MatchArm(usize),
    /// Head of a [`Expr::FullCellPath`].
    CellPathHead,
    /// Numeric value inside [`Expr::ValueWithUnit`].
    ValueWithUnit,
    /// Body expression of an [`Expr::Keyword`].
    Keyword,
    /// Segment `index` of a string or glob interpolation.
    Interpolation(usize),
    /// Attribute expression `index` in an [`Expr::AttributeBlock`].
    Attribute(usize),
    /// Item expression decorated by an [`Expr::AttributeBlock`].
    AttributeItem,
}

/// Visit every top-level element and redirection expression in `block`.
pub fn each_element<'a, B>(
    block: &'a Block,
    f: &mut impl FnMut(Role, &'a Expression) -> ControlFlow<B>,
) -> ControlFlow<B> {
    for (pipeline, written) in block.pipelines.iter().enumerate() {
        for (at, element) in written.elements.iter().enumerate() {
            let role = Role::Pipeline {
                pipeline,
                element: at,
            };
            f(role, &element.expr)?;
            if let Some(redir) = &element.redirection {
                each_redirection(redir, f)?;
            }
        }
    }
    ControlFlow::Continue(())
}

fn each_redirection<'a, B>(
    redir: &'a PipelineRedirection,
    f: &mut impl FnMut(Role, &'a Expression) -> ControlFlow<B>,
) -> ControlFlow<B> {
    let targets = match redir {
        PipelineRedirection::Single { target, .. } => [Some(target), None],
        PipelineRedirection::Separate { out, err } => [Some(out), Some(err)],
    };
    (targets.into_iter().flatten())
        .filter_map(|target| target.expr())
        .try_for_each(|expr| f(Role::Redirection, expr))
}

impl Expression {
    /// Visit every direct child expression of `self` (descending into child [`Block`]s via `working_set`),
    /// passing each child's [`Role`].
    pub fn each_child<'a, B>(
        &'a self,
        working_set: &'a StateWorkingSet,
        f: &mut impl FnMut(Role, &'a Expression) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        match &self.expr {
            Expr::RowCondition(block_id)
            | Expr::Subexpression(block_id)
            | Expr::Block(block_id)
            | Expr::Closure(block_id) => {
                let block = working_set.get_block(*block_id);
                each_element(block, f)?;
            }
            Expr::Range(range) => {
                for sub_expr in [&range.from, &range.next, &range.to].into_iter().flatten() {
                    f(Role::Range, sub_expr)?;
                }
            }
            Expr::Call(call) => {
                for (i, arg) in call.arguments.iter().enumerate() {
                    if let Some(sub_expr) = arg.expr() {
                        f(Role::CallArg(i), sub_expr)?;
                    }
                }
            }
            Expr::ExternalCall(head, args) => {
                f(Role::ExternalHead, head)?;
                for (i, arg) in args.iter().enumerate() {
                    f(Role::ExternalArg(i), arg.expr())?;
                }
            }
            Expr::UnaryNot(expr) | Expr::UnaryMinus(expr) | Expr::Collect(_, expr) => {
                f(Role::Unary, expr)?;
            }
            Expr::BinaryOp(lhs, op, rhs) => {
                f(Role::BinaryLhs, lhs)?;
                f(Role::BinaryOp, op)?;
                f(Role::BinaryRhs, rhs)?;
            }
            Expr::MatchBlock(arms) => {
                for (i, arm) in arms.iter().enumerate() {
                    if let Some(guard) = &arm.guard {
                        f(Role::MatchGuard(i), guard)?;
                    }
                    f(Role::MatchArm(i), &arm.body)?;
                }
            }
            Expr::List(items) => {
                for (i, item) in items.iter().enumerate() {
                    match item {
                        ListItem::Item(expr) | ListItem::Spread(_, expr) => {
                            f(Role::ListItem(i), expr)?;
                        }
                    }
                }
            }
            Expr::Record(items) => {
                for (i, item) in items.iter().enumerate() {
                    match item {
                        RecordItem::Spread(_, expr) => f(Role::RecordSpread(i), expr)?,
                        RecordItem::Pair(key, val) => {
                            f(Role::RecordKey(i), key)?;
                            f(Role::RecordVal(i), val)?;
                        }
                    }
                }
            }
            Expr::Table(table) => {
                for (i, column) in table.columns.iter().enumerate() {
                    f(Role::TableCol(i), column)?;
                }
                for (r, row) in table.rows.iter().enumerate() {
                    for (c, item) in row.iter().enumerate() {
                        f(Role::TableCell { row: r, col: c }, item)?;
                    }
                }
            }
            Expr::ValueWithUnit(vu) => f(Role::ValueWithUnit, &vu.expr)?,
            Expr::FullCellPath(fcp) => f(Role::CellPathHead, &fcp.head)?,
            Expr::Keyword(kw) => f(Role::Keyword, &kw.expr)?,
            Expr::StringInterpolation(vec) | Expr::GlobInterpolation(vec, _) => {
                for (i, item) in vec.iter().enumerate() {
                    f(Role::Interpolation(i), item)?;
                }
            }
            Expr::AttributeBlock(ab) => {
                for (i, attr) in ab.attributes.iter().enumerate() {
                    f(Role::Attribute(i), &attr.expr)?;
                }
                f(Role::AttributeItem, &ab.item)?;
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

/// Walk from `block` down to the deepest [`Expression`] whose span touches `at`
/// (`span.start <= at && at <= span.end`), returning the outer-to-inner path of `(Role, &Expression)`.
pub fn path_at<'a>(
    block: &'a Block,
    working_set: &'a StateWorkingSet,
    at: usize,
) -> Vec<(Role, &'a Expression)> {
    let mut path = Vec::new();
    let pick = |best: &mut Option<(Role, &'a Expression)>, role: Role, expr: &'a Expression| {
        if !expr.span.touches(at) {
            return;
        }
        let replace = match best {
            None => true,
            Some((_, prev)) => {
                // Prefer an expression that strictly contains `at`, or is non-garbage over
                // garbage on a shared boundary, or starts closer to `at`, or is the shorter of
                // two that start together. Garbage never wins a boundary it shares: what is
                // unfinished before the cursor (`@example { $x`) is where the cursor is, not the
                // empty item the parser puts after it.
                let prev_strict = prev.span.start < at && at < prev.span.end;
                let cur_strict = expr.span.start < at && at < expr.span.end;
                let (prev_garbage, cur_garbage) = (
                    matches!(prev.expr, Expr::Garbage),
                    matches!(expr.expr, Expr::Garbage),
                );
                if cur_strict != prev_strict {
                    cur_strict
                } else if prev_garbage != cur_garbage {
                    prev_garbage
                } else {
                    (expr.span.start, prev.span.len()) >= (prev.span.start, expr.span.len())
                }
            }
        };
        if replace {
            *best = Some((role, expr));
        }
    };

    let mut top = None;
    let _ = each_element::<()>(block, &mut |role, expr| {
        pick(&mut top, role, expr);
        ControlFlow::Continue(())
    });

    let mut next = top;
    while let Some(at) = next {
        path.push(at);
        next = None;
        let _ = (at.1).each_child::<()>(working_set, &mut |role, expr| {
            pick(&mut next, role, expr);
            ControlFlow::Continue(())
        });
    }
    path
}

/// Trait for traversing the AST
pub trait Traverse {
    /// Give `f` each expression this node begins with: the elements and redirections of a block,
    /// the targets of a redirection, an expression itself.
    fn each_root<'a, B>(
        &'a self,
        f: &mut impl FnMut(&'a Expression) -> ControlFlow<B>,
    ) -> ControlFlow<B>;

    /// Generic function that do flat_map on an AST node.
    /// Concatenates all recursive results on sub-expressions
    /// into the `results` accumulator.
    ///
    /// # Arguments
    /// * `f` - function that generates leaf elements
    /// * `results` - accumulator
    fn flat_map<'a, T, F>(&'a self, working_set: &'a StateWorkingSet, f: &F, results: &mut Vec<T>)
    where
        F: Fn(&'a Expression) -> Vec<T>,
    {
        let _ = self.each_root::<()>(&mut |expr| {
            // leaf elements generated by `f` for this expression
            results.extend(f(expr));
            expr.each_child(working_set, &mut |_, child| {
                child.flat_map(working_set, f, results);
                ControlFlow::Continue(())
            })
        });
    }

    /// Generic function that do find_map on an AST node.
    /// Return the first result found by applying `f` on sub-expressions.
    ///
    /// # Arguments
    /// * `f` - function that overrides the default behavior
    fn find_map<'a, T, F>(&'a self, working_set: &'a StateWorkingSet, f: &F) -> Option<T>
    where
        F: Fn(&'a Expression) -> ControlFlow<Option<T>>,
    {
        self.each_root(&mut |expr| match f(expr) {
            // behavior overridden by f
            ControlFlow::Break(Some(found)) => ControlFlow::Break(found),
            ControlFlow::Break(None) => ControlFlow::Continue(()),
            ControlFlow::Continue(()) => expr.each_child(working_set, &mut |_, child| match child
                .find_map(working_set, f)
            {
                Some(found) => ControlFlow::Break(found),
                None => ControlFlow::Continue(()),
            }),
        })
        .break_value()
    }
}

impl Traverse for Block {
    fn each_root<'a, B>(
        &'a self,
        f: &mut impl FnMut(&'a Expression) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        each_element(self, &mut |_, expr| f(expr))
    }
}

impl Traverse for PipelineRedirection {
    fn each_root<'a, B>(
        &'a self,
        f: &mut impl FnMut(&'a Expression) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        each_redirection(self, &mut |_, expr| f(expr))
    }
}

impl Traverse for Expression {
    fn each_root<'a, B>(
        &'a self,
        f: &mut impl FnMut(&'a Expression) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        f(self)
    }
}
