use std::sync::Arc;

use crate::{
    DeclId, FromValue, ShellError, Span, Spanned, Value,
    engine::{Argument, Stack, StateWorkingSet, named_flags::call_has_flag},
};

use super::{DataSlice, ParserInfo};

/// Contains the information for a call being made to a declared command.
#[derive(Debug, Clone)]
pub struct Call {
    /// The declaration ID of the command to be invoked.
    pub decl_id: DeclId,
    /// The span encompassing the command name, before the arguments.
    pub head: Span,
    /// The span encompassing the command name and all arguments.
    pub span: Span,
    /// The base index of the arguments for this call within the
    /// [argument stack](crate::engine::ArgumentStack).
    pub args_base: usize,
    /// The number of [`Argument`]s for the call. Note that this just counts the number of
    /// `Argument` entries on the stack, and has nothing to do with the actual number of positional
    /// or spread arguments.
    pub args_len: usize,
}

impl Call {
    /// Build a new call with arguments.
    pub fn build(decl_id: DeclId, head: Span) -> CallBuilder {
        CallBuilder {
            inner: Call {
                decl_id,
                head,
                span: head,
                args_base: 0,
                args_len: 0,
            },
        }
    }

    /// Get the arguments for this call from the arguments stack.
    pub fn arguments<'a>(&self, stack: &'a Stack) -> &'a [Argument] {
        stack.arguments.get_args(self.args_base, self.args_len)
    }

    /// The span encompassing the arguments
    ///
    /// If there are no arguments the span covers where the first argument would exist
    ///
    /// If there are one or more arguments the span encompasses the start of the first argument to
    /// end of the last argument
    pub fn arguments_span(&self) -> Span {
        let past = self.head.past();
        Span::new(past.start, self.span.end)
    }

    /// The number of named arguments, with or without values.
    pub fn named_len(&self, stack: &Stack) -> usize {
        self.arguments(stack)
            .iter()
            .filter(|arg| matches!(arg, Argument::Named { .. } | Argument::Flag { .. }))
            .count()
    }

    /// Iterate through named arguments, with or without values.
    pub fn named_iter<'a>(
        &'a self,
        stack: &'a Stack,
    ) -> impl Iterator<Item = (Spanned<&'a str>, Option<&'a Value>)> + 'a {
        self.arguments(stack).iter().filter_map(
            |arg: &Argument| -> Option<(Spanned<&str>, Option<&Value>)> {
                match arg {
                    Argument::Flag {
                        data, name, span, ..
                    } => Some((
                        Spanned {
                            item: std::str::from_utf8(&data[*name]).expect("invalid arg name"),
                            span: *span,
                        },
                        None,
                    )),
                    Argument::Named {
                        data,
                        name,
                        span,
                        val,
                        ..
                    } => Some((
                        Spanned {
                            item: std::str::from_utf8(&data[*name]).expect("invalid arg name"),
                            span: *span,
                        },
                        Some(val),
                    )),
                    _ => None,
                }
            },
        )
    }

    /// Get a named argument's value by name. Returns [`None`] for named arguments with no value as
    /// well.
    pub fn get_named_arg<'a>(&self, stack: &'a Stack, flag_name: &str) -> Option<&'a Value> {
        // Optimized to avoid str::from_utf8()
        self.arguments(stack)
            .iter()
            .find_map(|arg: &Argument| -> Option<Option<&Value>> {
                match arg {
                    Argument::Flag { data, name, .. } if &data[*name] == flag_name.as_bytes() => {
                        Some(None)
                    }
                    Argument::Named {
                        data, name, val, ..
                    } if &data[*name] == flag_name.as_bytes() => Some(Some(val)),
                    _ => None,
                }
            })
            .flatten()
    }

    /// The number of positional arguments, excluding spread arguments.
    pub fn positional_len(&self, stack: &Stack) -> usize {
        self.arguments(stack)
            .iter()
            .filter(|arg| matches!(arg, Argument::Positional { .. }))
            .count()
    }

    /// Iterate through positional arguments. Does not include spread arguments.
    pub fn positional_iter<'a>(&self, stack: &'a Stack) -> impl Iterator<Item = &'a Value> {
        self.arguments(stack).iter().filter_map(|arg| match arg {
            Argument::Positional { val, .. } => Some(val),
            _ => None,
        })
    }

    /// Get a positional argument by index. Does not include spread arguments.
    pub fn positional_nth<'a>(&self, stack: &'a Stack, index: usize) -> Option<&'a Value> {
        self.positional_iter(stack).nth(index)
    }

    /// Returns every argument to the rest parameter, as well as whether each argument
    /// is spread or a normal positional argument (true for spread, false for normal)
    pub fn rest_iter<'a>(
        &self,
        stack: &'a Stack,
        start: usize,
    ) -> impl Iterator<Item = (&'a Value, bool)> + 'a {
        self.arguments(stack)
            .iter()
            .filter_map(|arg| match arg {
                Argument::Positional { val, .. } => Some((val, false)),
                Argument::Spread { vals, .. } => Some((vals, true)),
                _ => None,
            })
            .skip(start)
    }

    /// Returns all of the positional arguments including and after `start`, with spread arguments
    /// flattened into a single `Vec`.
    pub fn rest_iter_flattened(
        &self,
        stack: &Stack,
        start: usize,
    ) -> Result<Vec<Value>, ShellError> {
        let mut acc = vec![];
        for (rest_val, spread) in self.rest_iter(stack, start) {
            if spread {
                match rest_val {
                    Value::List { vals, .. } => acc.extend(vals.iter().cloned()),
                    Value::Range { .. } => acc.extend(
                        rest_val
                            .clone()
                            .expand_bounded_range(self.head)?
                            .into_list()?,
                    ),
                    Value::Nothing { .. } => (),
                    Value::Error { error, .. } => return Err(ShellError::clone(error)),
                    _ => {
                        return Err(ShellError::CannotSpreadAsList {
                            span: rest_val.span(),
                        });
                    }
                }
            } else {
                acc.push(rest_val.clone());
            }
        }
        Ok(acc)
    }

    /// Get a parser info argument by name.
    pub fn get_parser_info<'a>(&self, stack: &'a Stack, name: &str) -> Option<&'a ParserInfo> {
        self.arguments(stack)
            .iter()
            .find_map(|argument| match argument {
                Argument::ParserInfo {
                    data,
                    name: name_slice,
                    info,
                } if &data[*name_slice] == name.as_bytes() => Some(info.as_ref()),
                _ => None,
            })
    }

    /// Get a parser info argument by name and read it with `get`, such as
    /// [`ParserInfo::block_id`]. It's an error if the call has no parser info named `name`, or if
    /// `get` finds a different kind of value there.
    pub fn req_parser_info<'a, T>(
        &self,
        stack: &'a Stack,
        name: &str,
        get: impl FnOnce(&'a ParserInfo) -> Option<T>,
    ) -> Result<T, ShellError> {
        let info = self
            .get_parser_info(stack, name)
            .ok_or_else(|| ShellError::CantFindColumn {
                col_name: name.into(),
                span: None,
                src_span: self.head,
            })?;
        get(info).ok_or_else(|| ShellError::NushellFailedSpanned {
            msg: format!("Parser info `{name}` holds the wrong kind of value"),
            label: format!("found {info:?}"),
            span: self.head,
        })
    }

    /// Check if a boolean flag is set at const-eval time. A switch given a value that isn't a
    /// bool is an error.
    pub fn has_flag_const(
        &self,
        working_set: &StateWorkingSet,
        stack: &Stack,
        flag_name: &str,
    ) -> Result<bool, ShellError> {
        call_has_flag(self, stack, working_set.get_decl(self.decl_id), flag_name)
    }

    /// Get a typed named argument. `CallExt::get_flag` uses this at runtime too.
    pub fn get_flag_const<T: FromValue>(
        &self,
        stack: &Stack,
        name: &str,
    ) -> Result<Option<T>, ShellError> {
        // Null flags that are not type-accepted are dropped in normalize_call_arguments.
        // Remaining null values are intentional (flag type accepts nothing).
        self.get_named_arg(stack, name)
            .cloned()
            .map(T::from_value)
            .transpose()
    }

    /// Get a required positional argument. `CallExt::req` uses this at runtime too.
    pub fn req_const<T: FromValue>(&self, stack: &Stack, pos: usize) -> Result<T, ShellError> {
        let val = self.positional_nth(stack, pos).cloned().ok_or_else(|| {
            match self.positional_len(stack).checked_sub(1) {
                None => ShellError::AccessEmptyContent { span: self.head },
                Some(max_idx) => ShellError::AccessBeyondEnd {
                    max_idx,
                    span: self.head,
                },
            }
        })?;
        T::from_value(val)
    }

    /// Get an optional positional argument; a `null` counts as missing. `CallExt::opt` uses this
    /// at runtime too.
    pub fn opt_const<T: FromValue>(
        &self,
        stack: &Stack,
        pos: usize,
    ) -> Result<Option<T>, ShellError> {
        self.positional_nth(stack, pos)
            .filter(|v| !v.is_nothing())
            .cloned()
            .map(T::from_value)
            .transpose()
    }

    /// Get the rest of the positional arguments, with spreads flattened. `CallExt::rest` uses
    /// this at runtime too.
    pub fn rest_const<T: FromValue>(
        &self,
        stack: &Stack,
        starting_pos: usize,
    ) -> Result<Vec<T>, ShellError> {
        self.rest_iter_flattened(stack, starting_pos)?
            .into_iter()
            .map(|val| {
                let is_list = matches!(val, Value::List { .. });
                T::from_value(val).map_err(|err| hint_list_spread(err, is_list))
            })
            .collect()
    }

    /// Returns a span encompassing the entire call.
    pub fn span(&self) -> Span {
        self.span
    }

    /// Resets the [`Stack`] to its state before the call was made.
    pub fn leave(&self, stack: &mut Stack) {
        // A call without arguments put nothing on the stack, and its `args_base` was never set,
        // so leaving its frame would remove every argument on the stack.
        if self.args_len > 0 {
            stack.arguments.leave_frame(self.args_base);
        }
    }
}

/// Utility struct for building a [`Call`] with arguments on the [`Stack`].
pub struct CallBuilder {
    inner: Call,
}

impl CallBuilder {
    /// Add an argument to the [`Stack`] and reference it from the [`Call`].
    pub fn add_argument(&mut self, stack: &mut Stack, argument: Argument) -> &mut Self {
        if self.inner.args_len == 0 {
            self.inner.args_base = stack.arguments.get_base();
        }
        self.inner.args_len += 1;
        if let Some(span) = argument.span() {
            self.inner.span = self.inner.span.merge(span);
        }
        stack.arguments.push(argument);
        self
    }

    /// Add a positional argument to the [`Stack`] and reference it from the [`Call`].
    pub fn add_positional(&mut self, stack: &mut Stack, span: Span, val: Value) -> &mut Self {
        self.add_argument(stack, Argument::Positional { span, val })
    }

    /// Add a spread argument to the [`Stack`] and reference it from the [`Call`].
    pub fn add_spread(&mut self, stack: &mut Stack, span: Span, vals: Value) -> &mut Self {
        self.add_argument(stack, Argument::Spread { span, vals })
    }

    /// Add a flag (no-value named) argument to the [`Stack`] and reference it from the [`Call`].
    pub fn add_flag(
        &mut self,
        stack: &mut Stack,
        name: impl AsRef<str>,
        short: impl AsRef<str>,
        span: Span,
    ) -> &mut Self {
        let (data, name, short) = data_from_name_and_short(name.as_ref(), short.as_ref());
        self.add_argument(
            stack,
            Argument::Flag {
                data,
                name,
                short,
                span,
            },
        )
    }

    /// Add a named argument to the [`Stack`] and reference it from the [`Call`].
    pub fn add_named(
        &mut self,
        stack: &mut Stack,
        name: impl AsRef<str>,
        short: impl AsRef<str>,
        span: Span,
        val: Value,
    ) -> &mut Self {
        let (data, name, short) = data_from_name_and_short(name.as_ref(), short.as_ref());
        self.add_argument(
            stack,
            Argument::Named {
                data,
                name,
                short,
                span,
                val,
            },
        )
    }

    /// Produce the finished [`Call`] from the builder.
    ///
    /// The call should be entered / run before any other calls are constructed, because the
    /// argument stack will be reset when they exit.
    pub fn finish(&self) -> Call {
        self.inner.clone()
    }
}

/// Explain how to pass the items of a list when a command expects a single value.
///
/// A list given to a command argument is not spread over the rest parameter on its own, so
/// `rm $files` fails with `can't convert list<string> to string`. Tell the user about the
/// spread operator instead of leaving them to guess what went wrong.
fn hint_list_spread(err: ShellError, value_is_list: bool) -> ShellError {
    if !value_is_list {
        return err;
    }

    match err {
        ShellError::CantConvert {
            to_type,
            from_type,
            span,
            help,
        } if help.as_ref().map(|help| help.is_empty()).unwrap_or(true) => ShellError::CantConvert {
            to_type,
            from_type,
            span,
            help: Some(super::LIST_SPREAD_HINT.into()),
        },
        err => err,
    }
}

fn data_from_name_and_short(name: &str, short: &str) -> (Arc<[u8]>, DataSlice, DataSlice) {
    let data: Vec<u8> = name.bytes().chain(short.bytes()).collect();
    let data: Arc<[u8]> = data.into();
    let name = DataSlice {
        start: 0,
        len: name.len().try_into().expect("flag name too big"),
    };
    let short = DataSlice {
        start: name.start.checked_add(name.len).expect("flag name too big"),
        len: short.len().try_into().expect("flag short name too big"),
    };
    (data, name, short)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaving_a_call_without_arguments_keeps_the_stack() {
        let mut stack = Stack::new();
        let mut outer = Call::build(DeclId::new(0), Span::test_data());
        outer.add_positional(&mut stack, Span::test_data(), Value::test_int(1));
        let outer = outer.finish();

        Call::build(DeclId::new(1), Span::test_data())
            .finish()
            .leave(&mut stack);

        assert_eq!(outer.positional_len(&stack), 1);
    }

    #[test]
    fn list_argument_hints_at_the_spread_operator() {
        let mut stack = Stack::new();
        let mut call = Call::build(DeclId::new(0), Span::test_data());
        call.add_positional(
            &mut stack,
            Span::test_data(),
            Value::test_list(vec![Value::test_string("a.txt")]),
        );
        let call = call.finish();

        let err = call
            .rest_const::<String>(&stack, 0)
            .expect_err("a list is not a string");

        match err {
            ShellError::CantConvert {
                help: Some(help), ..
            } => assert!(
                help.contains("spread operator"),
                "help should mention the spread operator, got: {help}"
            ),
            other => panic!("expected a conversion error with a help message, got: {other:?}"),
        }
    }

    #[test]
    fn required_argument_does_not_hint_at_the_spread_operator() {
        let mut stack = Stack::new();
        let mut call = Call::build(DeclId::new(0), Span::test_data());
        call.add_positional(
            &mut stack,
            Span::test_data(),
            Value::test_list(vec![Value::test_string("a.txt")]),
        );
        let call = call.finish();

        let err = call
            .req_const::<String>(&stack, 0)
            .expect_err("a list is not a string");

        match err {
            ShellError::CantConvert { help, .. } => {
                assert!(help.is_none(), "no spread hint for a required parameter")
            }
            other => panic!("expected a conversion error, got: {other:?}"),
        }
    }
}
