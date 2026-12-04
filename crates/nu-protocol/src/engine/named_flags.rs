//! Helpers for signature-aware named flag handling (null omit/pass-through and
//! long-key record flag spreads).
//!
//! Used by IR evaluation before dispatch and by const evaluation when building
//! IR-shaped calls.

use std::sync::Arc;

use crate::{
    CompareTypes, Flag, Record, ShellError, Signature, Span, Type, Value,
    engine::{Argument, Command, Stack},
    ir::{self, DataSlice},
    shell_error::generic::GenericError,
};

/// Whether a named flag's value type accepts `nothing`/`null`.
#[inline]
pub fn flag_type_accepts_nothing(flag: &Flag) -> bool {
    flag.type_accepts_nothing()
}

/// Checks the value given to a switch, as in `--all=$x`, which must be a bool. The parser checks
/// a value whose type it knows, so this catches one that is only known when the call runs. A flag
/// that takes a value passes.
pub fn check_switch_value(flag: &Flag, value: &Value, span: Span) -> Result<(), ShellError> {
    if flag.arg.is_none() && !matches!(value, Value::Bool { .. }) {
        return Err(ShellError::CantConvert {
            to_type: Type::Bool.to_string(),
            from_type: value.get_type().to_string(),
            span,
            help: Some(format!("`--{}` is a switch; use true or false", flag.long)),
        });
    }
    Ok(())
}

/// Whether `call` sets the flag `flag_name` of `decl`, for a command's `has_flag`.
///
/// `--flag` and `--flag=true` set a switch, and `--flag=false` clears it. Any other value is an
/// error for a switch, and only shows that a flag taking a value is present.
pub fn call_has_flag(
    call: &ir::Call,
    stack: &Stack,
    decl: &dyn Command,
    flag_name: &str,
) -> Result<bool, ShellError> {
    match call
        .named_iter(stack)
        .find(|(name, _)| name.item == flag_name)
    {
        None => Ok(false),
        Some((_, None)) => Ok(true),
        Some((_, Some(Value::Bool { val, .. }))) => Ok(*val),
        Some((name, Some(value))) => {
            // Only this rare case reads the signature, so the common ones stay cheap. The error
            // points at the argument, because a const value keeps the span it was written at.
            if let Some(flag) = decl.signature().get_long_flag(flag_name) {
                check_switch_value(&flag, value, name.span)?;
            }
            Ok(true)
        }
    }
}

pub fn find_signature_flag<'a>(
    signature: &'a Signature,
    long: &[u8],
    short: &[u8],
) -> Option<&'a Flag> {
    signature.named.iter().find(|flag| {
        (!long.is_empty() && flag.long.as_bytes() == long)
            || (!short.is_empty()
                && flag.short.is_some_and(|c| {
                    let mut buf = [0u8; 4];
                    c.encode_utf8(&mut buf).as_bytes() == short
                }))
    })
}

pub fn data_from_name_and_short(name: &str, short: &str) -> (Arc<[u8]>, DataSlice, DataSlice) {
    let data: Vec<u8> = name.bytes().chain(short.bytes()).collect();
    let data: Arc<[u8]> = data.into();
    // Flag names are parser identifiers — never near u32::MAX.
    #[allow(clippy::cast_possible_truncation)]
    let name_len = name.len() as u32;
    #[allow(clippy::cast_possible_truncation)]
    let short_len = short.len() as u32;
    let name = DataSlice {
        start: 0,
        len: name_len,
    };
    let short = DataSlice {
        start: name_len,
        len: short_len,
    };
    (data, name, short)
}

/// Expand a record into named/flag arguments for a call.
///
/// - `null` field values: passed through if the flag type accepts `nothing`, otherwise omitted
/// - switch flags (`--flag` with no value): `true` sets the flag, `false`/`null` omit it
/// - valued flags: non-null values become `--name value` (type-checked against the signature)
pub fn expand_flag_record(
    signature: &Signature,
    record: Record,
    spread_span: Span,
) -> Result<Vec<Argument>, ShellError> {
    let mut out = Vec::with_capacity(record.len());
    for (key, val) in record {
        let Some(flag) = signature.get_long_flag(&key) else {
            return Err(ShellError::Generic(GenericError::new(
                format!("Unknown flag `{key}` in spread record"),
                format!("`{key}` is not a named argument of this command"),
                spread_span,
            )));
        };

        let short = flag
            .short
            .map(|c| {
                let mut buf = [0u8; 4];
                c.encode_utf8(&mut buf).to_string()
            })
            .unwrap_or_default();
        let (data, name_slice, short_slice) = data_from_name_and_short(&flag.long, &short);

        if flag.arg.is_none() {
            // Switch: only `true` sets the flag; `false`/`null` omit (like `--flag=false`).
            match val {
                Value::Bool { val: true, .. } => {
                    out.push(Argument::Flag {
                        data,
                        name: name_slice,
                        short: short_slice,
                        span: spread_span,
                    });
                }
                Value::Bool { val: false, .. } | Value::Nothing { .. } => {}
                other => {
                    return Err(ShellError::CantConvert {
                        to_type: "bool".into(),
                        from_type: other.get_type().to_string(),
                        span: other.span(),
                        help: Some(format!(
                            "spread field `{key}` is a switch; use true/false or omit/null"
                        )),
                    });
                }
            }
        } else if val.is_nothing() && !flag_type_accepts_nothing(&flag) {
            // Null → omit when the flag type does not accept nothing.
        } else {
            // A range for a flag that takes a list of numbers becomes that list, as it does after
            // `--name`.
            let val = match &flag.arg {
                Some(shape) if shape.to_type().takes_range_as_list() => {
                    val.expand_bounded_range(spread_span)?
                }
                _ => val,
            };
            if !val.is_nothing()
                && let Some(shape) = &flag.arg
            {
                let expected = shape.to_type();
                if !val.is_assignable_to(&expected) {
                    let mut help =
                        format!("spread field `{key}` does not match the type of `--{key}`");
                    if let Some(detail) = val.explain_type_mismatch(&expected) {
                        help.push('\n');
                        help.push_str(&detail);
                    }
                    return Err(ShellError::CantConvert {
                        to_type: expected.to_string(),
                        from_type: val.get_type().to_string(),
                        span: val.span(),
                        help: Some(help),
                    });
                }
            }
            out.push(Argument::Named {
                data,
                name: name_slice,
                short: short_slice,
                span: spread_span,
                val,
            });
        }
    }
    Ok(out)
}

/// Whether this signature can accept a list rest spread.
pub fn can_rest_spread(signature: &Signature) -> bool {
    signature.rest_positional.is_some() || signature.allows_unknown_args
}

/// Error when a list is spread into a command that has no rest parameter to receive it.
pub fn list_spread_without_rest_error(spread_span: Span) -> ShellError {
    ShellError::Generic(GenericError::new(
        "Cannot spread a list into this command",
        "This command has no ...rest parameter to receive a list spread. Use a record to spread named flags, e.g. ...{flag: value}",
        spread_span,
    ))
}

/// Error when a list (or null rest-mode) is spread while required positionals remain unbound.
pub fn list_spread_before_required_error(spread_span: Span) -> ShellError {
    ShellError::Generic(GenericError::new(
        "Cannot spread a list before required positional arguments are provided",
        "List spreads fill rest arguments. Provide required positionals first, or use a record to spread named flags, e.g. ...{flag: value}",
        spread_span,
    ))
}

/// Apply signature-aware null handling and expand record spreads for engine [`Argument`]s.
///
/// List spreads are rejected when the command has no rest parameter (and does not allow
/// unknown args), so `...$list` cannot be silently dropped on named-only commands.
pub fn normalize_engine_arguments(
    signature: &Signature,
    args: Vec<Argument>,
) -> Result<Vec<Argument>, ShellError> {
    let mut expanded = Vec::with_capacity(args.len());
    let mut position = 0;

    for arg in args {
        match arg {
            // A range given for a list parameter becomes the list it counts through.
            Argument::Positional { span, val } => {
                let val = match signature.get_positional(position) {
                    Some(param) if param.shape.to_type().takes_range_as_list() => {
                        val.expand_bounded_range(span)?
                    }
                    _ => val,
                };
                position = position.saturating_add(1);
                expanded.push(Argument::Positional { span, val });
            }
            Argument::Named {
                data,
                name,
                short,
                span,
                val: val @ Value::Range { .. },
            } => {
                let val = match find_signature_flag(signature, &data[name], &data[short])
                    .and_then(|flag| flag.arg.as_ref())
                {
                    Some(shape) if shape.to_type().takes_range_as_list() => {
                        val.expand_bounded_range(span)?
                    }
                    _ => val,
                };
                expanded.push(Argument::Named {
                    data,
                    name,
                    short,
                    span,
                    val,
                });
            }
            Argument::Named {
                data,
                name,
                short,
                span,
                val: Value::Nothing { .. },
            } => {
                let accepts = find_signature_flag(signature, &data[name], &data[short])
                    .is_some_and(flag_type_accepts_nothing);
                if accepts {
                    expanded.push(Argument::Named {
                        data,
                        name,
                        short,
                        span,
                        val: Value::nothing(span),
                    });
                }
                // else: null → omit
            }
            Argument::Spread {
                vals,
                span: spread_span,
            } => match vals.expand_bounded_range(spread_span)? {
                // Positional arguments after a list spread fill the rest parameter.
                vals @ Value::List { .. } if can_rest_spread(signature) => {
                    position = usize::MAX;
                    expanded.push(Argument::Spread {
                        vals,
                        span: spread_span,
                    });
                }
                Value::Record { val, .. } => {
                    expanded.extend(expand_flag_record(
                        signature,
                        val.into_owned(),
                        spread_span,
                    )?);
                }
                vals @ Value::List { .. } => {
                    if !can_rest_spread(signature) {
                        return Err(list_spread_without_rest_error(spread_span));
                    }
                    expanded.push(Argument::Spread {
                        vals,
                        span: spread_span,
                    });
                }
                vals @ (Value::Nothing { .. } | Value::Error { .. }) => {
                    expanded.push(Argument::Spread {
                        vals,
                        span: spread_span,
                    });
                }
                other => {
                    return Err(ShellError::CannotSpreadAsList { span: other.span() });
                }
            },
            other => expanded.push(other),
        }
    }

    Ok(expanded)
}
