use nu_protocol::{
    CompareTypes, ParseError, Span, Type, TypeSet,
    ast::{
        Assignment, Block, Comparison, Expr, Expression, Math, Operator, Pipeline, Range, Traverse,
    },
    combined_type_string,
    engine::StateWorkingSet,
};
use std::{cell::RefCell, ops::ControlFlow};

/// Whether `is_supported` accepts `ty` or, if it is a `oneof`, any of its members. An operator
/// takes a `oneof` as soon as one member works, see [`type_combinations`].
fn supports_type(ty: &Type, is_supported: impl Fn(&Type) -> bool) -> bool {
    match ty {
        Type::OneOf(types) => types.iter().any(is_supported),
        ty => is_supported(ty),
    }
}

fn type_error(
    op: Operator,
    op_span: Span,
    lhs: &Expression,
    rhs: &Expression,
    is_supported: fn(&Type) -> bool,
) -> (Type, Option<ParseError>) {
    let is_supported = |ty| {
        supports_type(ty, |ty| {
            is_supported(ty) || matches!(ty, Type::Any | Type::Custom(_))
        })
    };
    let err = match (is_supported(&lhs.ty), is_supported(&rhs.ty)) {
        (true, true) => ParseError::OperatorIncompatibleTypes {
            op: op.as_str(),
            lhs: lhs.ty.clone(),
            rhs: rhs.ty.clone(),
            op_span,
            lhs_span: lhs.span,
            rhs_span: rhs.span,
            help: op.incompatible_types_help(&lhs.ty, &rhs.ty),
        },
        (true, false) => ParseError::OperatorUnsupportedType {
            op: op.as_str(),
            unsupported: rhs.ty.clone(),
            op_span,
            unsupported_span: rhs.span,
            help: None,
        },
        (false, _) => ParseError::OperatorUnsupportedType {
            op: op.as_str(),
            unsupported: lhs.ty.clone(),
            op_span,
            unsupported_span: lhs.span,
            help: None,
        },
    };
    (Type::Any, Some(err))
}

pub fn type_compatible(dst: &Type, src: &Type) -> bool {
    src.is_assignable_to(dst)
}

fn type_combinations<'a, F, IL, IR>(op: F, lhs_tys: IL, rhs_ty: IR) -> Option<Type>
where
    F: Fn(&Type, &Type) -> Option<Type>,
    IL: IntoIterator<Item = &'a Type>,
    IR: IntoIterator<Item = &'a Type> + Clone,
{
    lhs_tys
        .into_iter()
        .flat_map(|lhs| rhs_ty.clone().into_iter().filter_map(|rhs| op(lhs, rhs)))
        .reduce(Type::union)
}

fn operator_check<F>(op: F, on_any: impl Into<Option<Type>>, lhs: &Type, rhs: &Type) -> Option<Type>
where
    F: Fn(&Type, &Type) -> Option<Type>,
{
    use std::slice::from_ref as as_slice;
    let on_any = on_any.into();

    match (lhs, rhs) {
        (Type::Any, _) | (_, Type::Any) if let Some(on_any) = on_any => Some(on_any),
        (Type::OneOf(lhs_oneof), Type::OneOf(rhs_oneof)) => {
            type_combinations(op, lhs_oneof.iter(), rhs_oneof.iter())
        }
        (Type::OneOf(lhs_oneof), rhs) => type_combinations(op, lhs_oneof.iter(), as_slice(rhs)),
        (lhs, Type::OneOf(rhs_oneof)) => type_combinations(op, as_slice(lhs), rhs_oneof.iter()),
        (lhs, rhs) => op(lhs, rhs),
    }
}

// covers number types for operand type checking. this is correct for (at least) these operations:
// - add
// - subtract
// - multiply
// - floor_divide
// - modulo
// - pow
fn number_types(lhs: &Type, rhs: &Type) -> Option<Type> {
    Some(match (lhs, rhs) {
        (Type::Int, Type::Int) => Type::Int,
        (Type::Int | Type::Number, Type::Int | Type::Number) => Type::Number,
        (Type::Float, Type::Int | Type::Float | Type::Number)
        | (Type::Int | Type::Number, Type::Float) => Type::Float,
        _ => return None,
    })
}

mod math {
    use super::*;

    fn commutative<F>(op: F) -> impl Fn(&Type, &Type) -> Option<Type>
    where
        F: Fn(&Type, &Type) -> Option<Type>,
    {
        move |lhs, rhs| op(lhs, rhs).or_else(|| op(rhs, lhs))
    }

    pub(super) fn add(lhs: &Type, rhs: &Type) -> Option<Type> {
        fn reversible_op(lhs: &Type, rhs: &Type) -> Option<Type> {
            Some(match (lhs, rhs) {
                (lhs, rhs) if let Some(out) = number_types(lhs, rhs) => out,

                (Type::String, Type::String) => Type::String,
                // TODO: should this include glob
                (Type::Date, Type::Duration) => Type::Date,

                (Type::Duration, Type::Duration) => Type::Duration,
                (Type::Filesize, Type::Filesize) => Type::Filesize,

                (Type::Custom(a), Type::Custom(b)) if a == b => Type::Custom(a.clone()),
                (Type::Custom(a), _) => Type::Custom(a.clone()),

                _ => return None,
            })
        }
        operator_check(commutative(reversible_op), Type::Any, lhs, rhs)
    }

    pub(super) fn subtract(lhs: &Type, rhs: &Type) -> Option<Type> {
        fn op(lhs: &Type, rhs: &Type) -> Option<Type> {
            Some(match (lhs, rhs) {
                (lhs, rhs) if let Some(out) = number_types(lhs, rhs) => out,

                (Type::Date, Type::Date) => Type::Duration,
                (Type::Date, Type::Duration) => Type::Date,

                (Type::Duration, Type::Duration) => Type::Duration,
                (Type::Filesize, Type::Filesize) => Type::Filesize,

                (Type::Custom(a), Type::Custom(b)) if a == b => Type::Custom(a.clone()),
                (Type::Custom(a), _) => Type::Custom(a.clone()),

                _ => return None,
            })
        }
        operator_check(op, Type::Any, lhs, rhs)
    }

    pub(super) fn multiply(lhs: &Type, rhs: &Type) -> Option<Type> {
        fn reversible_op(lhs: &Type, rhs: &Type) -> Option<Type> {
            Some(match (lhs, rhs) {
                (lhs, rhs) if let Some(out) = number_types(lhs, rhs) => out,

                (Type::Filesize, Type::Int | Type::Float | Type::Number) => Type::Filesize,
                (Type::Duration, Type::Int | Type::Float | Type::Number) => Type::Duration,

                (Type::Custom(a), Type::Custom(b)) if a == b => Type::Custom(a.clone()),
                (Type::Custom(a), _) => Type::Custom(a.clone()),

                _ => return None,
            })
        }
        operator_check(commutative(reversible_op), Type::Any, lhs, rhs)
    }

    pub(super) fn divide(lhs: &Type, rhs: &Type) -> Option<Type> {
        fn op(lhs: &Type, rhs: &Type) -> Option<Type> {
            Some(match (lhs, rhs) {
                (
                    Type::Int | Type::Float | Type::Number,
                    Type::Int | Type::Float | Type::Number,
                ) => Type::Float,

                (Type::Filesize, Type::Filesize) => Type::Float,
                (Type::Duration, Type::Duration) => Type::Float,

                (Type::Filesize, Type::Int | Type::Float | Type::Number) => Type::Filesize,
                (Type::Duration, Type::Int | Type::Float | Type::Number) => Type::Duration,

                (Type::Custom(a), Type::Custom(b)) if a == b => Type::Custom(a.clone()),
                (Type::Custom(a), _) => Type::Custom(a.clone()),

                _ => return None,
            })
        }
        operator_check(op, Type::Any, lhs, rhs)
    }

    pub(super) fn floor_divide(lhs: &Type, rhs: &Type) -> Option<Type> {
        fn op(lhs: &Type, rhs: &Type) -> Option<Type> {
            Some(match (lhs, rhs) {
                (lhs, rhs) if let Some(out) = number_types(lhs, rhs) => out,

                (Type::Filesize, Type::Filesize) => Type::Int,
                (Type::Duration, Type::Duration) => Type::Int,

                (Type::Filesize, Type::Int | Type::Float | Type::Number) => Type::Filesize,
                (Type::Duration, Type::Int | Type::Float | Type::Number) => Type::Duration,

                (Type::Custom(a), Type::Custom(b)) if a == b => Type::Custom(a.clone()),
                (Type::Custom(a), _) => Type::Custom(a.clone()),

                _ => return None,
            })
        }
        operator_check(op, Type::Any, lhs, rhs)
    }

    pub(super) fn modulo(lhs: &Type, rhs: &Type) -> Option<Type> {
        fn op(lhs: &Type, rhs: &Type) -> Option<Type> {
            Some(match (lhs, rhs) {
                (lhs, rhs) if let Some(out) = number_types(lhs, rhs) => out,

                (Type::Filesize, Type::Filesize) => Type::Filesize,
                (Type::Duration, Type::Duration) => Type::Duration,

                (Type::Filesize, Type::Int | Type::Float | Type::Number) => Type::Filesize,
                (Type::Duration, Type::Int | Type::Float | Type::Number) => Type::Duration,

                (Type::Custom(a), Type::Custom(b)) if a == b => Type::Custom(a.clone()),
                (Type::Custom(a), _) => Type::Custom(a.clone()),

                _ => return None,
            })
        }
        operator_check(op, Type::Any, lhs, rhs)
    }

    pub(super) fn pow(lhs: &Type, rhs: &Type) -> Option<Type> {
        fn op(lhs: &Type, rhs: &Type) -> Option<Type> {
            Some(match (lhs, rhs) {
                (lhs, rhs) if let Some(out) = number_types(lhs, rhs) => out,

                (Type::Custom(a), Type::Custom(b)) if a == b => Type::Custom(a.clone()),
                (Type::Custom(a), _) => Type::Custom(a.clone()),

                _ => return None,
            })
        }
        operator_check(op, Type::Any, lhs, rhs)
    }

    pub(super) fn concatenate(lhs: &Type, rhs: &Type) -> Option<Type> {
        fn op(lhs: &Type, rhs: &Type) -> Option<Type> {
            Some(match (lhs, rhs) {
                (Type::List(a), Type::List(b)) => {
                    Type::list(a.as_ref().clone().union(b.as_ref().clone()))
                }
                (Type::Table(a), Type::Table(b)) => Type::Table(a.clone().union(b.clone())),
                (Type::Table(table), Type::List(list)) => {
                    Type::list(Type::Record(table.clone()).union(list.as_ref().clone()))
                }
                // A range joins a list as the list of numbers it counts through.
                (Type::Range, Type::List(list)) => {
                    Type::list(Type::Number.union(list.as_ref().clone()))
                }
                (Type::Range, Type::Range) => Type::list(Type::Number),
                (Type::String, Type::String) => Type::String,
                // TODO: should this include glob
                (Type::Binary, Type::Binary) => Type::Binary,

                (Type::Custom(a), Type::Custom(b)) if a == b => Type::Custom(a.clone()),
                (Type::Custom(a), _) => Type::Custom(a.clone()),

                _ => return None,
            })
        }
        operator_check(commutative(op), Type::Any, lhs, rhs)
    }
}

/// Custom comparisons may return a bool (semver, matrix) or another custom
/// value (polars expressions). Parse-time only has the type name, so allow both.
fn custom_comparison_type(name: &str) -> Type {
    Type::one_of([Type::Bool, Type::Custom(name.into())])
}

fn ord_cmp_op(lhs: &Type, rhs: &Type) -> Option<Type> {
    fn op(lhs: &Type, rhs: &Type) -> Option<Type> {
        Some(match (lhs, rhs) {
            (Type::Int | Type::Float | Type::Number, Type::Int | Type::Float | Type::Number) => {
                Type::Bool
            }

            (Type::String, Type::String) => Type::Bool,
            (Type::Duration, Type::Duration) => Type::Bool,
            (Type::Date, Type::Date) => Type::Bool,
            (Type::Filesize, Type::Filesize) => Type::Bool,
            (Type::Bool, Type::Bool) => Type::Bool,

            (Type::Custom(a), Type::Custom(b)) if a == b => custom_comparison_type(a),
            (Type::Custom(a), _) => custom_comparison_type(a),

            (Type::Nothing, _) | (_, Type::Nothing) => Type::Nothing, // TODO: is this right
            // TODO: should this include:
            // - binary
            // - glob
            // - list
            // - table
            // - record
            // - range
            _ => return None,
        })
    }
    operator_check(op, Type::Bool, lhs, rhs)
}

/// The result type of `older-than` and `newer-than`: a datetime on the left, and a datetime or a
/// duration (counted back from now) on the right. `nothing` passes through, as it does for `<`.
///
/// An `any` operand doesn't excuse the other one: `where modified older-than '2wk'` has an `any`
/// column on the left, and the quoted duration on the right is still an error. Where the other
/// operand fits, an `any` makes the result `bool`, as it does for `<`.
fn point_in_time_cmp_op(lhs: &Type, rhs: &Type) -> Option<Type> {
    fn op(lhs: &Type, rhs: &Type) -> Option<Type> {
        Some(match (lhs, rhs) {
            (Type::Date, Type::Date | Type::Duration) => Type::Bool,
            (Type::Custom(a), _) | (Type::Any, Type::Custom(a)) => custom_comparison_type(a),
            (Type::Any, Type::Date | Type::Duration | Type::Nothing | Type::Any)
            | (Type::Date | Type::Nothing, Type::Any) => Type::Bool,
            (Type::Nothing, _) | (_, Type::Nothing) => Type::Nothing,
            _ => return None,
        })
    }
    operator_check(op, None, lhs, rhs)
}

fn str_cmp_op(lhs: &Type, rhs: &Type) -> Option<Type> {
    fn op(lhs: &Type, rhs: &Type) -> Option<Type> {
        Some(match (lhs, rhs) {
            (Type::String | Type::Any, Type::String | Type::Any) => Type::Bool,
            // TODO: should this include glob?
            (Type::Custom(a), Type::Custom(b)) if a == b => custom_comparison_type(a),
            (Type::Custom(a), _) => custom_comparison_type(a),
            _ => return None,
        })
    }
    operator_check(op, None, lhs, rhs)
}

/// The type of `-x` for an operand of type `ty`, or `None` if values of that type can't be
/// negated. Negation multiplies by -1, so it is typed like that multiplication.
pub fn negation_type(ty: &Type) -> Option<Type> {
    math::multiply(ty, &Type::Int)
}

fn in_op(lhs: &Type, rhs: &Type) -> Option<Type> {
    /// Whether a value of type `t` can be equal to an element of type `u`. Ints and floats
    /// compare by value at runtime (`1 == 1.0`), so they are compatible here too.
    fn element_compatible(t: &Type, u: &Type) -> bool {
        match u {
            Type::OneOf(members) => members.iter().any(|u| element_compatible(t, u)),
            u => type_compatible(t, u) || number_types(t, u).is_some(),
        }
    }

    fn op(lhs: &Type, rhs: &Type) -> Option<Type> {
        Some(match (lhs, rhs) {
            (t, Type::List(u)) if element_compatible(t, u) => Type::Bool,
            (Type::Int | Type::Float | Type::Number, Type::Range) => Type::Bool,
            (Type::String, Type::String) => Type::Bool,
            (Type::String, Type::Record(_)) => Type::Bool,
            (Type::Custom(a), Type::Custom(b)) if a == b => custom_comparison_type(a),
            (Type::Custom(a), _) => custom_comparison_type(a),
            _ => return None,
        })
    }
    operator_check(op, Type::Any, lhs, rhs)
}

fn has_op(lhs: &Type, rhs: &Type) -> Option<Type> {
    in_op(rhs, lhs)
}

/// Whether `ty` can be on the right of `in` or on the left of `has`.
fn is_container(ty: &Type) -> bool {
    matches!(
        ty,
        Type::List(_) | Type::Range | Type::String | Type::Record(_) | Type::Custom(_) | Type::Any
    )
}

// Custom math/boolean ops still return the custom type. Comparison-class ops
// use `custom_comparison_type` (`oneof<bool, custom>`).
pub fn math_result_type(
    working_set: &mut StateWorkingSet,
    lhs: &mut Expression,
    op: &mut Expression,
    rhs: &mut Expression,
) -> (Type, Option<ParseError>) {
    let &Expr::Operator(operator) = &op.expr else {
        *op = Expression::garbage(working_set, op.span);
        return (
            Type::Any,
            Some(ParseError::IncompleteMathExpression(op.span)),
        );
    };
    match operator {
        Operator::Math(Math::Add) => match math::add(&lhs.ty, &rhs.ty) {
            Some(ty) => (ty, None),
            None => {
                *op = Expression::garbage(working_set, op.span);
                type_error(operator, op.span, lhs, rhs, |ty| {
                    matches!(
                        ty,
                        Type::Int
                            | Type::Float
                            | Type::Number
                            | Type::String
                            | Type::Date
                            | Type::Duration
                            | Type::Filesize,
                    )
                })
            }
        },
        Operator::Math(Math::Subtract) => match math::subtract(&lhs.ty, &rhs.ty) {
            Some(ty) => (ty, None),
            None => {
                *op = Expression::garbage(working_set, op.span);
                type_error(operator, op.span, lhs, rhs, |ty| {
                    matches!(
                        ty,
                        Type::Int
                            | Type::Float
                            | Type::Number
                            | Type::Date
                            | Type::Duration
                            | Type::Filesize
                    )
                })
            }
        },
        Operator::Math(Math::Multiply) => match math::multiply(&lhs.ty, &rhs.ty) {
            Some(ty) => (ty, None),
            None => {
                *op = Expression::garbage(working_set, op.span);
                type_error(operator, op.span, lhs, rhs, |ty| {
                    matches!(
                        ty,
                        Type::Int | Type::Float | Type::Number | Type::Duration | Type::Filesize,
                    )
                })
            }
        },
        Operator::Math(Math::Divide) => match math::divide(&lhs.ty, &rhs.ty) {
            Some(ty) => (ty, None),
            None => {
                *op = Expression::garbage(working_set, op.span);
                type_error(operator, op.span, lhs, rhs, |ty| {
                    matches!(
                        ty,
                        Type::Int | Type::Float | Type::Number | Type::Filesize | Type::Duration
                    )
                })
            }
        },
        Operator::Math(Math::FloorDivide) => match math::floor_divide(&lhs.ty, &rhs.ty) {
            Some(ty) => (ty, None),
            None => {
                *op = Expression::garbage(working_set, op.span);
                type_error(operator, op.span, lhs, rhs, |ty| {
                    matches!(
                        ty,
                        Type::Int | Type::Float | Type::Number | Type::Filesize | Type::Duration
                    )
                })
            }
        },
        Operator::Math(Math::Modulo) => match math::modulo(&lhs.ty, &rhs.ty) {
            Some(ty) => (ty, None),
            None => {
                *op = Expression::garbage(working_set, op.span);
                type_error(operator, op.span, lhs, rhs, |ty| {
                    matches!(
                        ty,
                        Type::Int | Type::Float | Type::Number | Type::Filesize | Type::Duration
                    )
                })
            }
        },
        Operator::Math(Math::Pow) => match math::pow(&lhs.ty, &rhs.ty) {
            Some(ty) => (ty, None),
            None => {
                *op = Expression::garbage(working_set, op.span);
                type_error(operator, op.span, lhs, rhs, |ty| {
                    matches!(ty, Type::Int | Type::Float | Type::Number)
                })
            }
        },
        Operator::Math(Math::Concatenate) => match math::concatenate(&lhs.ty, &rhs.ty) {
            Some(ty) => (ty, None),
            None => {
                *op = Expression::garbage(working_set, op.span);
                let is_supported = |ty| {
                    supports_type(ty, |ty| {
                        matches!(
                            ty,
                            Type::List(_)
                                | Type::Table(_)
                                | Type::Range
                                | Type::String
                                | Type::Binary
                                | Type::Any
                                | Type::Custom(_)
                        )
                    })
                };
                let help = if matches!(lhs.ty, Type::List(_) | Type::Table(_))
                    || matches!(rhs.ty, Type::List(_) | Type::Table(_))
                {
                    Some(
                        "if you meant to append a value to a list or a record to a table, use the `append` command or wrap the value in a list. For example: `$list ++ $value` should be `$list ++ [$value]` or `$list | append $value`.",
                    )
                } else {
                    None
                };
                let err = match (is_supported(&lhs.ty), is_supported(&rhs.ty)) {
                    (true, true) => ParseError::OperatorIncompatibleTypes {
                        op: operator.as_str(),
                        lhs: lhs.ty.clone(),
                        rhs: rhs.ty.clone(),
                        op_span: op.span,
                        lhs_span: lhs.span,
                        rhs_span: rhs.span,
                        help,
                    },
                    (true, false) => ParseError::OperatorUnsupportedType {
                        op: operator.as_str(),
                        unsupported: rhs.ty.clone(),
                        op_span: op.span,
                        unsupported_span: rhs.span,
                        help,
                    },
                    (false, _) => ParseError::OperatorUnsupportedType {
                        op: operator.as_str(),
                        unsupported: lhs.ty.clone(),
                        op_span: op.span,
                        unsupported_span: lhs.span,
                        help,
                    },
                };
                (Type::Any, Some(err))
            }
        },
        Operator::Boolean(_) => {
            let out = operator_check(
                |lhs, rhs| {
                    Some(match (lhs, rhs) {
                        (Type::Bool, Type::Bool) => Type::Bool,
                        (Type::Custom(a), Type::Custom(b)) if a == b => Type::Custom(a.clone()),
                        (Type::Custom(a), _) => Type::Custom(a.clone()),
                        _ => return None,
                    })
                },
                Type::Any,
                &lhs.ty,
                &rhs.ty,
            );
            match out {
                Some(ty) => (ty, None),
                None => {
                    *op = Expression::garbage(working_set, op.span);
                    type_error(operator, op.span, lhs, rhs, |ty| matches!(ty, Type::Bool))
                }
            }
        }
        Operator::Comparison(
            Comparison::LessThan
            | Comparison::LessThanOrEqual
            | Comparison::GreaterThan
            | Comparison::GreaterThanOrEqual,
        ) => match ord_cmp_op(&lhs.ty, &rhs.ty) {
            Some(ty) => (ty, None),
            None => {
                *op = Expression::garbage(working_set, op.span);
                type_error(operator, op.span, lhs, rhs, |ty| {
                    matches!(
                        ty,
                        Type::Int
                            | Type::Float
                            | Type::Number
                            | Type::String
                            | Type::Filesize
                            | Type::Duration
                            | Type::Date
                            | Type::Bool
                            | Type::Nothing
                    )
                })
            }
        },
        Operator::Comparison(Comparison::Equal | Comparison::NotEqual) => {
            match (&lhs.ty, &rhs.ty) {
                (Type::Custom(a), Type::Custom(b)) if a == b => (custom_comparison_type(a), None),
                (Type::Custom(a), _) => (custom_comparison_type(a), None),
                _ => (Type::Bool, None),
            }
        }
        Operator::Comparison(
            Comparison::RegexMatch
            | Comparison::NotRegexMatch
            | Comparison::StartsWith
            | Comparison::NotStartsWith
            | Comparison::EndsWith
            | Comparison::NotEndsWith,
        ) => match str_cmp_op(&lhs.ty, &rhs.ty) {
            Some(ty) => (ty, None),
            None => {
                *op = Expression::garbage(working_set, op.span);
                type_error(operator, op.span, lhs, rhs, |ty| matches!(ty, Type::String))
            }
        },
        Operator::Comparison(Comparison::OlderThan | Comparison::NewerThan) => {
            match point_in_time_cmp_op(&lhs.ty, &rhs.ty) {
                Some(ty) => (ty, None),
                None => {
                    *op = Expression::garbage(working_set, op.span);
                    type_error(operator, op.span, lhs, rhs, |ty| {
                        matches!(ty, Type::Date | Type::Duration)
                    })
                }
            }
        }
        Operator::Comparison(Comparison::In | Comparison::NotIn) => match in_op(&lhs.ty, &rhs.ty) {
            Some(ty) => (ty, None),
            None => {
                let err = if supports_type(&rhs.ty, is_container) {
                    ParseError::OperatorIncompatibleTypes {
                        op: operator.as_str(),
                        lhs: lhs.ty.clone(),
                        rhs: rhs.ty.clone(),
                        op_span: op.span,
                        lhs_span: lhs.span,
                        rhs_span: rhs.span,
                        help: None,
                    }
                } else {
                    ParseError::OperatorUnsupportedType {
                        op: operator.as_str(),
                        unsupported: rhs.ty.clone(),
                        op_span: op.span,
                        unsupported_span: rhs.span,
                        help: None,
                    }
                };
                *op = Expression::garbage(working_set, op.span);
                (Type::Any, Some(err))
            }
        },
        Operator::Comparison(Comparison::Has | Comparison::NotHas) => {
            match has_op(&lhs.ty, &rhs.ty) {
                Some(ty) => (ty, None),
                None => {
                    *op = Expression::garbage(working_set, op.span);
                    let err = if supports_type(&lhs.ty, is_container) {
                        ParseError::OperatorIncompatibleTypes {
                            op: operator.as_str(),
                            lhs: lhs.ty.clone(),
                            rhs: rhs.ty.clone(),
                            op_span: op.span,
                            lhs_span: lhs.span,
                            rhs_span: rhs.span,
                            help: None,
                        }
                    } else {
                        ParseError::OperatorUnsupportedType {
                            op: operator.as_str(),
                            unsupported: lhs.ty.clone(),
                            op_span: op.span,
                            unsupported_span: lhs.span,
                            help: None,
                        }
                    };
                    (Type::Any, Some(err))
                }
            }
        }
        Operator::Bits(_) => {
            let out = operator_check(
                |lhs, rhs| {
                    Some(match (lhs, rhs) {
                        (Type::Int, Type::Int) => Type::Int,
                        _ => return None,
                    })
                },
                Type::Any,
                &lhs.ty,
                &rhs.ty,
            );
            match out {
                Some(ty) => (ty, None),
                None => {
                    *op = Expression::garbage(working_set, op.span);
                    type_error(operator, op.span, lhs, rhs, |ty| matches!(ty, Type::Int))
                }
            }
        }
        Operator::Assignment(Assignment::AddAssign) => {
            compound_assignment_result_type(working_set, lhs, op, rhs, operator, Math::Add)
        }
        Operator::Assignment(Assignment::ConcatenateAssign) => {
            compound_assignment_result_type(working_set, lhs, op, rhs, operator, Math::Concatenate)
        }
        Operator::Assignment(Assignment::DivideAssign) => {
            compound_assignment_result_type(working_set, lhs, op, rhs, operator, Math::Divide)
        }
        Operator::Assignment(Assignment::MultiplyAssign) => {
            compound_assignment_result_type(working_set, lhs, op, rhs, operator, Math::Multiply)
        }
        Operator::Assignment(Assignment::SubtractAssign) => {
            compound_assignment_result_type(working_set, lhs, op, rhs, operator, Math::Subtract)
        }
        Operator::Assignment(Assignment::Assign) => {
            let err = if type_compatible(&lhs.ty, &rhs.ty) {
                None
            } else {
                *op = Expression::garbage(working_set, op.span);
                Some(ParseError::OperatorIncompatibleTypes {
                    op: operator.as_str(),
                    lhs: lhs.ty.clone(),
                    rhs: rhs.ty.clone(),
                    op_span: op.span,
                    lhs_span: lhs.span,
                    rhs_span: rhs.span,
                    help: None,
                })
            };
            (Type::Nothing, err)
        }
    }
}

/// Determine the possible output types of a pipeline.
pub fn check_pipeline_type(
    working_set: &StateWorkingSet,
    pipeline: &Pipeline,
    input_type: &Type,
) -> Result<Type, (Type, Vec<ParseError>)> {
    let mut input_type = input_type.clone();
    let mut output_errors: Vec<ParseError> = Vec::new();

    for elem in &pipeline.elements {
        if elem.redirection.is_some() {
            input_type = Type::Any;
            continue;
        }
        // Only handle pipeline type checking of calls here.
        let Expr::Call(call) = &elem.expr.expr else {
            // NOTE[1]: Calls with `$in` are wrapped in `Expr::Collect` so are handled in this
            // branch.
            // This allows `ls | sort-by { open -r $in.name | lines | length }` to type
            // check, despite the fact `open` does not support `record` input.
            // This is thanks to `parse_internal_call` adding `Type::Nothing` to possible input
            // types.
            //
            // see NOTE[2]
            input_type = elem.expr.ty.clone();
            continue;
        };
        // Dynamic percent dispatch uses a placeholder decl_id that is rewritten later in IR.
        // Defer type constraints for this call at parse/type-check time.
        if call.parser_info.contains_key("percent_forced_builtin") {
            input_type = Type::Any;
            continue;
        }

        // NOTE[2]: unlike `parse_internal_call`, `Type::Nothing` is not added to input types.
        let output_type = working_set.decl_output_type(call.decl_id, Some(&input_type));

        if let Some(output_type) = output_type {
            // Keywords such as `if` have `any` in their signature, but parsing computes a more
            // precise output type from their blocks (e.g. the union of the branch types).
            input_type = if output_type == Type::Any
                && elem.expr.ty != Type::Error
                && working_set.get_decl(call.decl_id).is_keyword()
            {
                elem.expr.ty.clone()
            } else {
                output_type
            };
            continue;
        }

        let types_string = match &input_type {
            Type::OneOf(types) => combined_type_string(types.iter(), "or"),
            ty => combined_type_string(std::slice::from_ref(ty).iter(), "or"),
        };

        let Some(types_string) = types_string else {
            output_errors.push(ParseError::InternalError(
                "Pipeline has no type at this point".to_string(),
                elem.expr.span,
            ));
            continue;
        };

        output_errors.push(ParseError::InputMismatch(types_string, call.head));

        input_type = working_set
            .decl_output_type(call.decl_id, None)
            .unwrap_or(Type::Any);
    }

    if output_errors.is_empty() {
        Ok(input_type)
    } else {
        Err((input_type, output_errors))
    }
}

/// Returns a `ParseError::OutputMismatch` (or `InternalError` if `actual` has no displayable type)
/// when `actual` is assignable to none of the types in `expected`.
fn check_output_type<'a>(
    actual: &Type,
    expected: impl Iterator<Item = &'a Type> + Clone,
    span: Span,
) -> Option<ParseError> {
    if expected
        .clone()
        .any(|output| actual.is_assignable_to(output))
    {
        return None;
    }

    let current_ty_string = match actual {
        Type::OneOf(types) => combined_type_string(types.iter(), "or"),
        ty => combined_type_string(std::slice::from_ref(ty).iter(), "or"),
    };

    let Some(current_ty_string) = current_ty_string else {
        return Some(ParseError::InternalError(
            "Block has no type at this point".to_string(),
            span,
        ));
    };

    Some(ParseError::OutputMismatch(
        combined_type_string(expected, "or").unwrap_or_default(),
        current_ty_string,
        span,
    ))
}

/// Check explicit `return` calls in `block` against its declared output types,
/// without crossing into nested closures, row conditions, or inner definitions.
fn check_block_returns(
    working_set: &StateWorkingSet,
    block: &Block,
    items: &[(Type, Type)],
    errors: &mut Vec<ParseError>,
) {
    if items.iter().any(|(_, output)| *output == Type::Any) {
        return;
    }

    let errors = RefCell::new(errors);
    check_returns_in_block(working_set, block, items, &errors);
}

/// Traverses `block` and pushes output-type mismatch errors for every `return` that exits it.
fn check_returns_in_block(
    working_set: &StateWorkingSet,
    block: &Block,
    items: &[(Type, Type)],
    errors: &RefCell<&mut Vec<ParseError>>,
) {
    block.find_map(working_set, &|expr| {
        check_return_expr(working_set, expr, items, errors)
    });
}

/// Visitor for [`check_returns_in_block`]. Pushes an error for a `return` whose value fits
/// none of the outputs in `items`, and returns `Break(None)` for expressions whose nested
/// `return`s exit another block so `find_map` does not descend into them.
fn check_return_expr(
    working_set: &StateWorkingSet,
    expr: &Expression,
    items: &[(Type, Type)],
    errors: &RefCell<&mut Vec<ParseError>>,
) -> ControlFlow<Option<()>> {
    match &expr.expr {
        // `return` inside a closure or row condition exits that closure, not this block.
        Expr::Closure(_) | Expr::RowCondition(_) => ControlFlow::Break(None),
        // Attributes are metadata; only the decorated item runs in this block.
        Expr::AttributeBlock(ab) => {
            ab.item.find_map(working_set, &|e| {
                check_return_expr(working_set, e, items, errors)
            });
            ControlFlow::Break(None)
        }
        Expr::Call(call) if !call.parser_info.contains_key("percent_forced_builtin") => {
            if call.named_iter().any(|(flag, _, _)| flag.item == "help") {
                return ControlFlow::Break(None);
            }
            let decl = working_set.get_decl(call.decl_id);
            if !decl.is_keyword() {
                return ControlFlow::Continue(());
            }
            match decl.name() {
                "return" => {
                    let (ty, span) = match call.positional_iter().next() {
                        Some(arg) => (&arg.ty, arg.span),
                        None => (&Type::Nothing, call.head),
                    };
                    if *ty != Type::Error
                        && let Some(err) =
                            check_output_type(ty, items.iter().map(|(_, output)| output), span)
                    {
                        errors.borrow_mut().push(err);
                    }
                    ControlFlow::Continue(())
                }
                // Inline `catch` and `finally` clauses parse as `Expr::Closure` but compile
                // inline into the enclosing block, so `return` inside them exits this block.
                "try" => {
                    for arg in &call.arguments {
                        let Some(arg_expr) = arg.expr() else {
                            continue;
                        };
                        if let Expr::Keyword(kw) = &arg_expr.expr
                            && matches!(kw.keyword.as_ref(), b"catch" | b"finally")
                            && let Expr::Closure(block_id) = kw.expr.expr
                        {
                            check_returns_in_block(
                                working_set,
                                working_set.get_block(block_id),
                                items,
                                errors,
                            );
                        } else {
                            arg_expr.find_map(working_set, &|e| {
                                check_return_expr(working_set, e, items, errors)
                            });
                        }
                    }
                    ControlFlow::Break(None)
                }
                "def" | "export def" | "module" | "export module" | "export-env" => {
                    ControlFlow::Break(None)
                }
                _ => ControlFlow::Continue(()),
            }
        }
        _ => ControlFlow::Continue(()),
    }
}

pub fn check_block_input_output(working_set: &StateWorkingSet, block: &Block) -> Vec<ParseError> {
    // let inputs = block.input_types();
    let mut output_errors = vec![];

    let items = match block.signature.input_output_types.as_slice() {
        [] => &[(Type::Any, Type::Any)],
        items => items,
    };

    for (index, (input_type, _)) in items.iter().enumerate() {
        // The first entry with this input type checks all outputs for it.
        if items[..index].iter().any(|(input, _)| input == input_type) {
            continue;
        }
        let current_output_type = match block.pipelines.as_slice() {
            [] => input_type.clone(),
            pipelines => {
                pipelines
                    .iter()
                    .fold((input_type.clone(), Type::Nothing), |(ct, _), pipeline| {
                        let output_ty = match check_pipeline_type(working_set, pipeline, &ct) {
                            Ok(output_ty) => output_ty,
                            Err((output_ty, errors)) => {
                                output_errors.extend(errors);
                                output_ty
                            }
                        };
                        (Type::Nothing, output_ty)
                    })
                    .1
            }
        };

        // With several outputs for the same input, the body can give any of them.
        let outputs = items[index..]
            .iter()
            .filter(|(input, _)| input == input_type)
            .map(|(_, output)| output);
        let Some(span) = (match block.pipelines.as_slice() {
            [] => block.span,
            [.., last] => last.elements.last().map(|elem| elem.expr.span),
        }) else {
            continue;
        };

        if let Some(err) = check_output_type(&current_output_type, outputs, span) {
            output_errors.push(err);
        }
    }

    check_block_returns(working_set, block, items, &mut output_errors);

    output_errors
}

/// If one of the parts of the range isn't a number, a parse error is added to the working set
pub fn check_range_types(working_set: &mut StateWorkingSet, range: &mut Range) {
    let next_op_span = if range.next.is_some() {
        range.operator.next_op_span
    } else {
        range.operator.span
    };
    match (&mut range.from, &mut range.next, &mut range.to) {
        (Some(expr), _, _) | (None, Some(expr), Some(_)) | (None, None, Some(expr))
            if !type_compatible(&Type::Number, &expr.ty) =>
        {
            working_set.error(ParseError::OperatorUnsupportedType {
                op: "..",
                unsupported: expr.ty.clone(),
                op_span: next_op_span,
                unsupported_span: expr.span,
                help: None,
            });
            *expr = Expression::garbage(working_set, expr.span);
        }
        (Some(_), Some(rhs), _) | (Some(_), None, Some(rhs)) | (None, Some(_), Some(rhs))
            if !type_compatible(&Type::Number, &rhs.ty) =>
        {
            working_set.error(ParseError::OperatorUnsupportedType {
                op: "..",
                unsupported: rhs.ty.clone(),
                op_span: next_op_span,
                unsupported_span: rhs.span,
                help: None,
            });
            *rhs = Expression::garbage(working_set, rhs.span);
        }
        (Some(_), Some(_), Some(to)) if !type_compatible(&Type::Number, &to.ty) => {
            working_set.error(ParseError::OperatorUnsupportedType {
                op: "..",
                unsupported: to.ty.clone(),
                op_span: next_op_span,
                unsupported_span: to.span,
                help: None,
            });
            *to = Expression::garbage(working_set, to.span);
        }
        _ => (),
    }
}

/// Get the result type for a compound assignment operator
fn compound_assignment_result_type(
    working_set: &mut StateWorkingSet,
    lhs: &mut Expression,
    op: &mut Expression,
    rhs: &mut Expression,
    operator: Operator,
    operation: Math,
) -> (Type, Option<ParseError>) {
    let math_expr = Expr::Operator(Operator::Math(operation));
    let mut math_op = Expression::new(working_set, math_expr, op.span, Type::Any);
    match math_result_type(working_set, lhs, &mut math_op, rhs) {
        // There was a type error in the math expression, so propagate it
        (_, Some(err)) => (Type::Any, Some(err)),
        // Operation type check okay, check regular assignment
        (ty, None) if type_compatible(&lhs.ty, &ty) => (Type::Nothing, None),
        // The math expression is fine, but we can't store the result back into the variable due to type mismatch
        (_, None) => {
            *op = Expression::garbage(working_set, op.span);
            let err = ParseError::OperatorIncompatibleTypes {
                op: operator.as_str(),
                lhs: lhs.ty.clone(),
                rhs: rhs.ty.clone(),
                op_span: op.span,
                lhs_span: lhs.span,
                rhs_span: rhs.span,
                help: Some(
                    "The result type of this operation is not compatible with the type of the variable.",
                ),
            };
            (Type::Nothing, Some(err))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{
        ast::{Bits, Boolean},
        engine::EngineState,
    };
    use strum::IntoEnumIterator;

    const LEFT: Span = Span { start: 0, end: 1 };
    const OPERATOR: Span = Span { start: 2, end: 3 };
    const RIGHT: Span = Span { start: 4, end: 5 };

    #[derive(Debug, PartialEq)]
    enum Blame {
        Left,
        Right,
        Pair,
    }

    fn operators() -> impl Iterator<Item = Operator> {
        Comparison::iter()
            .map(Operator::Comparison)
            .chain(Math::iter().map(Operator::Math))
            .chain(Boolean::iter().map(Operator::Boolean))
            .chain(Bits::iter().map(Operator::Bits))
    }

    fn operand_types() -> Vec<Type> {
        vec![
            Type::Int,
            Type::Float,
            Type::Number,
            Type::String,
            Type::Bool,
            Type::Date,
            Type::Duration,
            Type::Filesize,
            Type::Binary,
            Type::Nothing,
            Type::list(Type::Int),
            Type::list(Type::Any),
            Type::record(),
            Type::table(),
            Type::Range,
            Type::CellPath,
            Type::Glob,
            Type::Closure,
            Type::one_of([Type::Float, Type::table()]),
            Type::one_of([Type::Int, Type::String]),
            Type::one_of([Type::Nothing, Type::Bool]),
            Type::one_of([Type::list(Type::Int), Type::String]),
            Type::one_of([Type::Duration, Type::String]),
        ]
    }

    /// The operand that the error for `lhs operator rhs` points at, or `None` without an error.
    fn blame(operator: Operator, lhs: &Type, rhs: &Type) -> Option<Blame> {
        let engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let mut new =
            |expr, span, ty: &Type| Expression::new(&mut working_set, expr, span, ty.clone());
        let mut lhs = new(Expr::Nothing, LEFT, lhs);
        let mut op = new(Expr::Operator(operator), OPERATOR, &Type::Any);
        let mut rhs = new(Expr::Nothing, RIGHT, rhs);

        match math_result_type(&mut working_set, &mut lhs, &mut op, &mut rhs).1? {
            ParseError::OperatorIncompatibleTypes { .. } => Some(Blame::Pair),
            ParseError::OperatorUnsupportedType {
                unsupported,
                unsupported_span,
                ..
            } => {
                let (blame, operand) = match unsupported_span {
                    LEFT => (Blame::Left, &lhs),
                    RIGHT => (Blame::Right, &rhs),
                    span => panic!("unexpected span for `{operator}`: {span:?}"),
                };
                assert_eq!(unsupported, operand.ty, "type named for `{operator}`");
                Some(blame)
            }
            err => panic!("unexpected error for `{operator}`: {err:?}"),
        }
    }

    /// An operand is at fault if the operator takes its type with no other type. If each operand
    /// works with some other type, the pair is at fault.
    #[test]
    fn operator_errors_blame_the_operand_at_fault() {
        let types = operand_types();
        // Some operators take `nothing` with any type, which says nothing about that type.
        let is_partner = |partner: &Type, ty: &Type| {
            *ty == Type::Nothing || !supports_type(partner, |ty| *ty == Type::Nothing)
        };
        let mut wrong = vec![];

        for operator in operators() {
            let blamed: Vec<Vec<Option<Blame>>> = types
                .iter()
                .map(|lhs| types.iter().map(|rhs| blame(operator, lhs, rhs)).collect())
                .collect();

            for (lhs, row) in types.iter().zip(&blamed) {
                let fits_left = (types.iter().zip(row))
                    .any(|(rhs, blamed)| is_partner(rhs, lhs) && blamed.is_none());
                for (right, rhs) in types.iter().enumerate() {
                    let Some(blame) = &row[right] else {
                        continue;
                    };
                    let fits_right = (types.iter().zip(&blamed))
                        .any(|(lhs, row)| is_partner(lhs, rhs) && row[right].is_none());
                    let at_fault: &[Blame] = match (fits_left, fits_right) {
                        (true, true) => &[Blame::Pair],
                        (true, false) => &[Blame::Right],
                        (false, true) => &[Blame::Left],
                        (false, false) => &[Blame::Left, Blame::Right],
                    };
                    // A pair with a hint of its own, such as to swap the operands, is blamed as one.
                    let has_hint = operator.incompatible_types_help(lhs, rhs).is_some();
                    if !at_fault.contains(blame) && !(has_hint && *blame == Blame::Pair) {
                        wrong.push(format!(
                            "{lhs} {operator} {rhs}: blames {blame:?}, expected {at_fault:?}"
                        ));
                    }
                }
            }
        }

        assert!(
            wrong.is_empty(),
            "{} wrong:\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }
}
