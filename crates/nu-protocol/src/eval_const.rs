//! Implementation of const-evaluation
//!
//! This enables you to assign `const`-constants and execute parse-time code dependent on this.
//! e.g. `source $my_const`
use crate::{
    ENV_VARIABLE_ID, HistoryPath, IntoValue, PipelineData, Range, Record, ShellError, Span, Value,
    ast::{
        self, Bits, Block, Boolean, Call, Comparison, Expr, Expression, ListItem, Math, Operator,
        RecordItem, eval_operator,
    },
    engine::{
        Argument, Closure, CommandType, EngineState, Stack, StateWorkingSet,
        named_flags::normalize_engine_arguments,
    },
    ir, record,
    shell_error::generic::GenericError,
};
use nu_path::expand_path;
use nu_system::os_info::{get_kernel_version, get_os_arch, get_os_family, get_os_name};
use std::{
    borrow::Cow,
    collections::HashMap,
    path::{Path, PathBuf},
};

/// Create a Value for `$nu`.
// Note: When adding new constants to $nu, please update the doc at https://nushell.sh/book/special_variables.html
// or at least add a TODO/reminder issue in nushell.github.io so we don't lose track of it.
pub(crate) fn create_nu_constant(engine_state: &EngineState, span: Span) -> Value {
    fn canonicalize_path(engine_state: &EngineState, path: &Path) -> PathBuf {
        let cwd = engine_state.cwd_as_string(None).unwrap_or_default();

        if path.exists() {
            match nu_path::canonicalize_with(path, cwd) {
                Ok(canon_path) => canon_path,
                Err(_) => path.to_owned(),
            }
        } else {
            path.to_owned()
        }
    }

    let mut record = Record::new();

    let config_home = &engine_state.config_dirs.config_home;
    let canon_config_home = canonicalize_path(engine_state, config_home);

    record.push(
        "default-config-dir",
        Value::string(canon_config_home.to_string_lossy(), span),
    );

    record.push(
        "config-path",
        Value::string(
            canonicalize_path(engine_state, engine_state.config_dirs.config_file.as_path())
                .to_string_lossy(),
            span,
        ),
    );

    record.push(
        "env-path",
        Value::string(
            canonicalize_path(engine_state, engine_state.config_dirs.env_file.as_path())
                .to_string_lossy(),
            span,
        ),
    );

    record.push(
        "history-path",
        match &engine_state.config.history.path {
            HistoryPath::Disabled => Value::string("", span),
            HistoryPath::Custom(custom_path) => {
                let effective_path = if custom_path.is_dir() {
                    custom_path.join(engine_state.config.history.file_format.default_file_name())
                } else {
                    custom_path.clone()
                };
                let canon_hist_path = canonicalize_path(engine_state, &effective_path);
                Value::string(canon_hist_path.to_string_lossy(), span)
            }
            HistoryPath::Default => {
                // Use the same resolution path as history backends so `$nu.history-path`
                // always matches the file reedline opens.
                let hist_path = engine_state
                    .config
                    .history
                    .file_path(config_home)
                    .unwrap_or_else(|| {
                        config_home
                            .join(engine_state.config.history.file_format.default_file_name())
                    });
                let canon_hist_path = canonicalize_path(engine_state, &hist_path);
                Value::string(canon_hist_path.to_string_lossy(), span)
            }
        },
    );

    record.push(
        "loginshell-path",
        Value::string(
            canonicalize_path(engine_state, &config_home.join("login.nu")).to_string_lossy(),
            span,
        ),
    );

    #[cfg(feature = "plugin")]
    {
        // Prefer the live plugin_path (set once at startup from config_dirs).
        let plugin_path = engine_state
            .plugin_path
            .as_deref()
            .unwrap_or_else(|| engine_state.config_dirs.plugin_file.as_path());
        record.push(
            "plugin-path",
            Value::string(
                canonicalize_path(engine_state, plugin_path).to_string_lossy(),
                span,
            ),
        );
    }

    let home_dir = &engine_state.config_dirs.home_dir;
    record.push(
        "home-dir",
        if home_dir.as_os_str().is_empty() {
            Value::error(
                ShellError::Generic(GenericError::new(
                    "setting $nu.home-dir failed",
                    "Could not get home directory",
                    span,
                )),
                span,
            )
        } else {
            Value::string(
                canonicalize_path(engine_state, home_dir).to_string_lossy(),
                span,
            )
        },
    );

    record.push(
        "data-dir",
        Value::string(
            canonicalize_path(engine_state, &engine_state.config_dirs.data_home).to_string_lossy(),
            span,
        ),
    );

    record.push(
        "cache-dir",
        Value::string(
            canonicalize_path(engine_state, &engine_state.config_dirs.cache_home).to_string_lossy(),
            span,
        ),
    );

    record.push(
        "vendor-autoload-dirs",
        Value::list(
            engine_state
                .config_dirs
                .vendor_autoload_dirs
                .iter()
                .map(|path| Value::string(path.to_string_lossy(), span))
                .collect(),
            span,
        ),
    );

    record.push(
        "user-autoload-dirs",
        Value::list(
            engine_state
                .config_dirs
                .user_autoload_dirs
                .iter()
                .map(|path| Value::string(path.to_string_lossy(), span))
                .collect(),
            span,
        ),
    );

    record.push("temp-dir", {
        let canon_temp_path = canonicalize_path(engine_state, &std::env::temp_dir());
        Value::string(canon_temp_path.to_string_lossy(), span)
    });

    record.push("pid", Value::int(std::process::id().into(), span));

    record.push("os-info", {
        let ver = get_kernel_version();
        Value::record(
            record! {
                "name" => Value::string(get_os_name(), span),
                "arch" => Value::string(get_os_arch(), span),
                "family" => Value::string(get_os_family(), span),
                "kernel_version" => Value::string(ver, span),
            },
            span,
        )
    });

    record.push("startup-time", engine_state.startup_time().into_value(span));

    record.push(
        "is-interactive",
        Value::bool(engine_state.is_interactive, span),
    );

    record.push("is-login", Value::bool(engine_state.is_login, span));

    record.push(
        "history-enabled",
        Value::bool(engine_state.history_enabled, span),
    );

    record.push(
        "current-exe",
        if let Ok(current_exe) = std::env::current_exe() {
            Value::string(current_exe.to_string_lossy(), span)
        } else {
            Value::error(
                ShellError::Generic(GenericError::new(
                    "setting $nu.current-exe failed",
                    "Could not get current executable path",
                    span,
                )),
                span,
            )
        },
    );

    record.push("is-lsp", Value::bool(engine_state.is_lsp, span));
    record.push("is-mcp", Value::bool(engine_state.is_mcp, span));
    record.push("is-dap", Value::bool(engine_state.is_dap, span));

    Value::record(record, span)
}

fn eval_const_call(
    working_set: &StateWorkingSet,
    call: &Call,
    mut input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let decl = working_set.get_decl(call.decl_id);

    if !decl.is_const() {
        return Err(ShellError::NotAConstCommand { span: call.head });
    }

    if !decl.is_known_external() && call.named_iter().any(|(flag, _, _)| flag.item == "help") {
        // It would require re-implementing get_full_help() for const evaluation. Assuming that
        // getting help messages at parse-time is rare enough, we can simply disallow it.
        return Err(ShellError::NotAConstHelp { span: call.head });
    }

    // Keyword `if` needs AST branch structure; IR-shaped flat Values are not enough.
    if decl.command_type() == CommandType::Keyword && decl.name() == "if" {
        return eval_const_if(working_set, call, input);
    }

    // Keyword const: parse_const already set const_val; AST args include VarDecl (not a Value).
    if decl.command_type() == CommandType::Keyword && decl.name() == "const" {
        return Ok(PipelineData::empty());
    }

    // Make sure that iterating the value itself can be interrupted, as the IR
    // evaluator does: `1..10000000000 | math sum`.
    if let PipelineData::Value(value, ..) = &mut input {
        value.inject_signals(working_set.permanent());
    }
    let signature = decl.signature();
    // As the IR evaluator does, a range goes to a command that takes a list of numbers as one.
    let input = input.prepare_range_input(&signature, working_set.permanent());
    let mut stack = Stack::new();
    let ir_call = build_const_ir_call(working_set, call, &signature, &mut stack)?;
    let result = decl.run_const(working_set, &mut stack, &ir_call, input);
    ir_call.leave(&mut stack);
    // A command stopped by an interrupt returns what it had so far, or an
    // error about the input it didn't get.
    working_set.permanent().signals().check(&call.head)?;
    result
}

/// `data`, the output of a const command or block, as one value. A stream
/// stops at an interrupt, and the check after collecting it keeps the part
/// collected so far from being taken for the value: `const xs = 1..1000000000
/// | math abs` interrupted is an error, not a short list.
fn collect_const(
    working_set: &StateWorkingSet,
    data: PipelineData,
    span: Span,
) -> Result<Value, ShellError> {
    let value = data.into_value(span)?;
    working_set.permanent().signals().check(&span)?;
    Ok(value)
}

/// Evaluate a single const-call argument expression to a [`Value`].
///
/// A positional declared as [`SyntaxShape::Block`](crate::SyntaxShape::Block) parses to
/// [`Expr::Block`] and is materialized as a capture-free [`Closure`] so const commands can
/// read its source text (e.g. `attr example`). Captures are not known during const
/// evaluation (`block.captures` is filled at the end of parsing), so the closure must not be
/// executed. Closures and row conditions are deliberately left to [`eval_constant`], which
/// rejects them with `NotAConstant`; materializing them here would let e.g.
/// `const c = (echo {|| $v })` parse and then fail at runtime with a missing capture.
fn eval_const_call_arg(
    working_set: &StateWorkingSet,
    expr: &Expression,
) -> Result<Value, ShellError> {
    match &expr.expr {
        Expr::Block(block_id) => Ok(Value::closure(
            Closure {
                block_id: *block_id,
                captures: vec![],
            },
            expr.span,
        )),
        _ => eval_constant(working_set, expr),
    }
}

fn build_const_ir_call(
    working_set: &StateWorkingSet,
    call: &Call,
    signature: &crate::Signature,
    stack: &mut Stack,
) -> Result<ir::Call, ShellError> {
    let mut builder = ir::Call::build(call.decl_id, call.head);

    for arg in &call.arguments {
        match arg {
            ast::Argument::Positional(expr) | ast::Argument::Unknown(expr) => {
                let val = eval_const_call_arg(working_set, expr)?;
                builder.add_positional(stack, expr.span, val);
            }
            ast::Argument::Spread(expr) => {
                let val = eval_const_call_arg(working_set, expr)?;
                builder.add_spread(stack, expr.span, val);
            }
            ast::Argument::Named((long, short, maybe_expr)) => {
                let short_name = short.as_ref().map(|s| s.item.as_str()).unwrap_or("");
                if let Some(expr) = maybe_expr {
                    let val = eval_const_call_arg(working_set, expr)?;
                    builder.add_named(stack, &long.item, short_name, arg.span(), val);
                } else {
                    builder.add_flag(stack, &long.item, short_name, arg.span());
                }
            }
        }
    }

    for (name, expr) in &call.parser_info {
        let info = ir::ParserInfo::from_expression(name, expr).ok_or_else(|| {
            ShellError::NushellFailedSpanned {
                msg: format!("Parser info `{name}` has no compiled form"),
                label: format!("{} can't be parser info", expr.expr.description()),
                span: expr.span,
            }
        })?;
        let data: std::sync::Arc<[u8]> = name.as_bytes().into();
        let name_slice = ir::DataSlice {
            start: 0,
            len: name.len().try_into().expect("parser info name too big"),
        };
        builder.add_argument(
            stack,
            Argument::ParserInfo {
                data,
                name: name_slice,
                info: Box::new(info),
            },
        );
    }

    let mut ir_call = builder.finish();
    // Match runtime IR: expand record flag spreads and omit null named args that
    // do not accept `nothing`.
    let raw: Vec<Argument> = stack
        .arguments
        .drain_args(ir_call.args_base, ir_call.args_len)
        .collect();
    let expanded = normalize_engine_arguments(signature, raw)?;
    ir_call.args_len = expanded.len();
    for arg in expanded {
        stack.arguments.push(arg);
    }

    Ok(ir_call)
}

/// Const evaluation of `if` using AST structure (not IR-shaped call args).
fn eval_const_if(
    working_set: &StateWorkingSet,
    call: &Call,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let mut iter = call.positional_iter();
    let cond = iter.next().expect("checked through parser");
    let then_expr = iter.next().expect("checked through parser");
    let else_case = iter.next();

    let then_block = then_expr
        .as_block()
        .ok_or_else(|| ShellError::TypeMismatch {
            err_message: "expected block".into(),
            span: then_expr.span,
        })?;

    // A non-bool condition is the same type mismatch as when `if` runs.
    let condition = match eval_constant(working_set, cond)? {
        Value::Bool { val, .. } => val,
        other => {
            return Err(ShellError::TypeMismatch {
                err_message: "expected bool".into(),
                span: other.span(),
            });
        }
    };
    if condition {
        let block = working_set.get_block(then_block);
        eval_const_subexpression(working_set, block, input, block.span.unwrap_or(call.head))
    } else if let Some(else_case) = else_case {
        if let Some(else_expr) = else_case.as_keyword() {
            if let Some(block_id) = else_expr.as_block() {
                let block = working_set.get_block(block_id);
                eval_const_subexpression(working_set, block, input, block.span.unwrap_or(call.head))
            } else {
                eval_constant_with_input(working_set, else_expr, input)
            }
        } else {
            eval_constant_with_input(working_set, else_case, input)
        }
    } else {
        Ok(PipelineData::empty())
    }
}

/// The output of `block`'s last pipeline, with `input` going to the first.
///
/// Between pipelines this does what a `;` does when the block runs: a
/// stream is drained, raising an error it holds, a value is dropped, and the
/// next pipeline starts with no input.
pub fn eval_const_subexpression(
    working_set: &StateWorkingSet,
    block: &Block,
    mut input: PipelineData,
    span: Span,
) -> Result<PipelineData, ShellError> {
    for (index, pipeline) in block.pipelines.iter().enumerate() {
        if index > 0 {
            let previous = std::mem::replace(&mut input, PipelineData::empty());
            if !matches!(previous, PipelineData::Value(..)) {
                previous.drain()?;
            }
        }
        for element in pipeline.elements.iter() {
            if element.redirection.is_some() {
                return Err(ShellError::NotAConstant { span });
            }

            input = eval_constant_with_input(working_set, &element.expr, input)?
        }
    }

    Ok(input)
}

pub fn eval_constant_with_input(
    working_set: &StateWorkingSet,
    expr: &Expression,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    match &expr.expr {
        Expr::Call(call) => eval_const_call(working_set, call, input),
        Expr::Subexpression(block_id) => {
            let block = working_set.get_block(*block_id);
            eval_const_subexpression(working_set, block, input, expr.span(&working_set))
        }
        _ => eval_constant(working_set, expr).map(|v| PipelineData::value(v, None)),
    }
}

/// Evaluate a constant value at parse time
pub fn eval_constant(
    working_set: &StateWorkingSet,
    expr: &Expression,
) -> Result<Value, ShellError> {
    let expr_span = expr.span(&working_set);

    match &expr.expr {
        Expr::AttributeBlock(ab) => eval_constant(working_set, &ab.item),
        Expr::Bool(b) => Ok(Value::bool(*b, expr_span)),
        Expr::Int(i) => Ok(Value::int(*i, expr_span)),
        Expr::Float(f) => Ok(Value::float(*f, expr_span)),
        Expr::Binary(b) => Ok(Value::binary(b.clone(), expr_span)),
        Expr::Filepath(path, quoted) => {
            if *quoted {
                Ok(Value::string(path, expr_span))
            } else {
                let path = expand_path(path, true);
                Ok(Value::string(path.to_string_lossy(), expr_span))
            }
        }
        Expr::Directory(path, quoted) => {
            if path == "-" {
                Ok(Value::string("-", expr_span))
            } else if *quoted {
                Ok(Value::string(path, expr_span))
            } else {
                let path = expand_path(path, true);
                Ok(Value::string(path.to_string_lossy(), expr_span))
            }
        }
        Expr::Var(var_id) => working_set
            .get_variable(*var_id)
            .const_val
            .clone()
            .ok_or(ShellError::NotAConstant { span: expr_span }),
        Expr::CellPath(cell_path) => Ok(Value::cell_path(cell_path.clone(), expr_span)),
        Expr::FullCellPath(cell_path) => {
            let value = eval_constant(working_set, &cell_path.head)?;

            // Cell paths are usually case-sensitive, but we give $env
            // special treatment.
            let tail = if cell_path.head.expr == Expr::Var(ENV_VARIABLE_ID) {
                let mut tail = cell_path.tail.clone();
                if let Some(pm) = tail.first_mut() {
                    pm.make_insensitive();
                }
                Cow::Owned(tail)
            } else {
                Cow::Borrowed(&cell_path.tail)
            };
            value.follow_cell_path(&tail).map(Cow::into_owned)
        }
        Expr::DateTime(dt) => Ok(Value::date(*dt, expr_span)),
        Expr::List(list) => {
            let mut output = vec![];
            for item in list {
                match item {
                    ListItem::Item(expr) => output.push(eval_constant(working_set, expr)?),
                    ListItem::Spread(_, expr) => match eval_constant(working_set, expr)?
                        .expand_bounded_range(expr_span)?
                    {
                        Value::List { vals, .. } => output.extend(vals),
                        Value::Nothing { .. } => (),
                        _ => return Err(ShellError::CannotSpreadAsList { span: expr_span }),
                    },
                }
            }
            Ok(Value::list(output, expr_span))
        }
        Expr::Record(items) => {
            let mut record = Record::new();
            let mut col_names: HashMap<String, (Span, bool)> = HashMap::new();
            for item in items {
                match item {
                    RecordItem::Pair(col, val) => {
                        // avoid duplicate cols
                        let col_name = eval_constant(working_set, col)?.coerce_into_string()?;
                        let col_span = col.span(&working_set);
                        if let Some(&(orig_span, from_spread)) = col_names.get(&col_name) {
                            return Err(ShellError::ColumnDefinedTwice {
                                col_name,
                                second_use: col_span,
                                first_use: orig_span,
                                help: from_spread
                                    .then(|| ShellError::RECORD_SPREAD_DUPLICATE_HELP.into()),
                            });
                        } else {
                            col_names.insert(col_name.clone(), (col_span, false));
                            record.push(col_name, eval_constant(working_set, val)?);
                        }
                    }
                    RecordItem::Spread(_, inner) => {
                        let inner_span = inner.span(&working_set);
                        match eval_constant(working_set, inner)? {
                            Value::Record { val: inner_val, .. } => {
                                for (col_name, val) in inner_val.into_owned() {
                                    if let Some(&(orig_span, _)) = col_names.get(&col_name) {
                                        return Err(ShellError::ColumnDefinedTwice {
                                            col_name,
                                            second_use: inner_span,
                                            first_use: orig_span,
                                            help: Some(
                                                ShellError::RECORD_SPREAD_DUPLICATE_HELP.into(),
                                            ),
                                        });
                                    } else {
                                        col_names.insert(col_name.clone(), (inner_span, true));
                                        record.push(col_name, val);
                                    }
                                }
                            }
                            _ => {
                                return Err(ShellError::CannotSpreadAsRecord { span: inner_span });
                            }
                        }
                    }
                }
            }

            Ok(Value::record(record, expr_span))
        }
        Expr::Table(table) => {
            let mut output_headers = vec![];
            for expr in table.columns.as_ref() {
                let header = eval_constant(working_set, expr)?.coerce_into_string()?;
                if let Some(idx) = output_headers
                    .iter()
                    .position(|existing| existing == &header)
                {
                    let first_use = table.columns[idx].span(&working_set);
                    return Err(ShellError::ColumnDefinedTwice {
                        col_name: header,
                        second_use: expr_span,
                        first_use,
                        help: None,
                    });
                } else {
                    output_headers.push(header);
                }
            }

            let mut output_rows = vec![];
            for val in table.rows.as_ref() {
                let record = output_headers
                    .iter()
                    .zip(val.as_ref())
                    .map(|(col, expr)| eval_constant(working_set, expr).map(|val| (col.clone(), val)))
                    .collect::<Result<_, _>>()?;

                output_rows.push(Value::record(record, expr_span));
            }
            Ok(Value::list(output_rows, expr_span))
        }
        Expr::Keyword(kw) => eval_constant(working_set, &kw.expr),
        Expr::String(s) | Expr::RawString(s) => Ok(Value::string(s.clone(), expr_span)),
        Expr::Nothing => Ok(Value::nothing(expr_span)),
        Expr::ValueWithUnit(value) => match eval_constant(working_set, &value.expr)? {
            Value::Int { val, .. } => value.unit.item.build_value(val, value.unit.span),
            x => Err(ShellError::CantConvert {
                to_type: "unit value".into(),
                from_type: x.get_type().to_string(),
                span: value.expr.span(&working_set),
                help: None,
            }),
        },
        Expr::Call(call) => {
            let data = eval_const_call(working_set, call, PipelineData::empty())?;
            collect_const(working_set, data, expr_span)
        }
        Expr::Collect(_, expr) => Err(ShellError::NotAConstant { span: expr.span }),
        Expr::Subexpression(block_id) => {
            // If parsing errors exist in the subexpression, don't bother to evaluate it.
            if working_set
                .parse_errors
                .iter()
                .any(|error| expr_span.contains_span(error.span()))
            {
                return Err(ShellError::ParseErrorInConstant { span: expr_span });
            }
            let block = working_set.get_block(*block_id);
            let data = eval_const_subexpression(working_set, block, PipelineData::empty(), expr_span)?;
            collect_const(working_set, data, expr_span)
        }
        Expr::Range(range) => {
            let from = if let Some(f) = &range.from {
                eval_constant(working_set, f)?
            } else {
                Value::nothing(expr_span)
            };

            let next = if let Some(s) = &range.next {
                eval_constant(working_set, s)?
            } else {
                Value::nothing(expr_span)
            };

            let to = if let Some(t) = &range.to {
                eval_constant(working_set, t)?
            } else {
                Value::nothing(expr_span)
            };

            let mut range = Value::range(
                Range::new(from, next, to, range.operator.inclusion, expr_span)?,
                expr_span,
            );
            // As the IR evaluator does for a range literal, so counting through a constant range
            // later, or comparing it, stops on Ctrl-C.
            range.inject_signals(working_set.permanent());
            Ok(range)
        }
        Expr::UnaryNot(expr) => {
            // `as_bool` gives the same error as the VM's `not` for a value that isn't a bool. The
            // result's span differs: here it covers the whole `not x`, while the VM's `not` keeps
            // the operand's span.
            let value = eval_constant(working_set, expr)?;
            Ok(Value::bool(!value.as_bool()?, expr_span))
        }
        Expr::UnaryMinus(operand) => {
            // Negation is multiplication by -1, as in the IR compiler.
            let value = eval_constant(working_set, operand)?;
            value.mul(expr_span, &Value::int(-1, expr_span), expr_span)
        }
        Expr::BinaryOp(lhs, op, rhs) => {
            eval_const_binary_op(working_set, lhs, op, rhs, expr_span)
        }
        Expr::StringInterpolation(exprs) => {
            let config = working_set.get_config();
            let str = exprs
                .iter()
                .map(|expr| {
                    eval_constant(working_set, expr).map(|v| v.to_expanded_string(", ", config))
                })
                .collect::<Result<String, _>>()?;

            Ok(Value::string(str, expr_span))
        }
        Expr::GlobInterpolation(exprs, quoted) => {
            let config = working_set.get_config();
            let parts = exprs
                .iter()
                .map(|expr| {
                    eval_constant(working_set, expr).map(|v| v.to_expanded_string(", ", config))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let str = parts.concat();

            // An external argument such as `($d)/*` stays a string when `$d` is empty, as in the IR
            // compiler. Otherwise it would expand from the root directory.
            if expr.ty == crate::Type::Any && parts.first().is_some_and(String::is_empty) {
                Ok(Value::string(str, expr_span))
            } else {
                Ok(Value::glob(str, *quoted, expr_span))
            }
        }
        Expr::GlobPattern(pattern, quoted) => {
            // GlobPattern is similar to Filepath
            // But we don't want to expand path during eval time, it's required for `nu_engine::glob_from` to run correctly
            Ok(Value::glob(pattern, *quoted, expr_span))
        }
        // An external command only runs with the program. A closure's captures aren't known
        // until parsing ends (see `eval_const_call_arg`).
        Expr::ExternalCall(..)
        | Expr::RowCondition(_)
        | Expr::Closure(_)
        // These are never values: their command reads them from the AST.
        | Expr::Overlay(_)
        | Expr::MatchBlock(_) // match blocks are handled by `match`
        | Expr::Block(_) // blocks are handled directly by core commands
        | Expr::VarDecl(_)
        | Expr::Pattern(_) // patterns are handled by `let`, `mut` and `const`
        | Expr::AssignmentPattern(_) // and by assignments
        | Expr::ImportPattern(_)
        | Expr::Signature(_)
        | Expr::Operator(_)
        | Expr::Garbage => Err(ShellError::NotAConstant { span: expr_span }),
    }
}

/// Evaluates `lhs op rhs` at parse time. `and` and `or` only evaluate `rhs` when they need it.
fn eval_const_binary_op(
    working_set: &StateWorkingSet,
    lhs: &Expression,
    op: &Expression,
    rhs: &Expression,
    expr_span: Span,
) -> Result<Value, ShellError> {
    let op_span = op.span(&working_set);
    let op = eval_operator(op)?;

    match op {
        Operator::Boolean(boolean) => {
            let lhs = eval_constant(working_set, lhs)?;
            match boolean {
                Boolean::And => {
                    if lhs.is_false() {
                        Ok(Value::bool(false, expr_span))
                    } else {
                        let rhs = eval_constant(working_set, rhs)?;
                        lhs.and(op_span, &rhs, expr_span)
                    }
                }
                Boolean::Or => {
                    if lhs.is_true() {
                        Ok(Value::bool(true, expr_span))
                    } else {
                        let rhs = eval_constant(working_set, rhs)?;
                        lhs.or(op_span, &rhs, expr_span)
                    }
                }
                Boolean::Xor => {
                    let rhs = eval_constant(working_set, rhs)?;
                    lhs.xor(op_span, &rhs, expr_span)
                }
            }
        }
        Operator::Math(math) => {
            let lhs = eval_constant(working_set, lhs)?;
            let rhs = eval_constant(working_set, rhs)?;

            match math {
                Math::Add => lhs.add(op_span, &rhs, expr_span),
                Math::Subtract => lhs.sub(op_span, &rhs, expr_span),
                Math::Multiply => lhs.mul(op_span, &rhs, expr_span),
                Math::Divide => lhs.div(op_span, &rhs, expr_span),
                Math::FloorDivide => lhs.floor_div(op_span, &rhs, expr_span),
                Math::Modulo => lhs.modulo(op_span, &rhs, expr_span),
                Math::Pow => lhs.pow(op_span, &rhs, expr_span),
                Math::Concatenate => lhs.concat(op_span, &rhs, expr_span),
            }
        }
        Operator::Comparison(comparison) => {
            let lhs = eval_constant(working_set, lhs)?;
            let rhs = eval_constant(working_set, rhs)?;
            match comparison {
                Comparison::LessThan => lhs.lt(op_span, &rhs, expr_span),
                Comparison::LessThanOrEqual => lhs.lte(op_span, &rhs, expr_span),
                Comparison::GreaterThan => lhs.gt(op_span, &rhs, expr_span),
                Comparison::GreaterThanOrEqual => lhs.gte(op_span, &rhs, expr_span),
                Comparison::Equal => lhs.eq(op_span, &rhs, expr_span),
                Comparison::NotEqual => lhs.ne(op_span, &rhs, expr_span),
                Comparison::In => lhs.r#in(op_span, &rhs, expr_span),
                Comparison::NotIn => lhs.not_in(op_span, &rhs, expr_span),
                Comparison::Has => lhs.has(op_span, &rhs, expr_span),
                Comparison::NotHas => lhs.not_has(op_span, &rhs, expr_span),
                Comparison::StartsWith => lhs.starts_with(op_span, &rhs, expr_span),
                Comparison::NotStartsWith => lhs.not_starts_with(op_span, &rhs, expr_span),
                Comparison::EndsWith => lhs.ends_with(op_span, &rhs, expr_span),
                Comparison::NotEndsWith => lhs.not_ends_with(op_span, &rhs, expr_span),
                Comparison::OlderThan => {
                    check_point_in_time(&rhs, expr_span)?;
                    lhs.older_than(op_span, &rhs, expr_span)
                }
                Comparison::NewerThan => {
                    check_point_in_time(&rhs, expr_span)?;
                    lhs.newer_than(op_span, &rhs, expr_span)
                }
                Comparison::RegexMatch => {
                    lhs.regex_match(working_set.permanent_state, op_span, &rhs, false, expr_span)
                }
                Comparison::NotRegexMatch => {
                    lhs.regex_match(working_set.permanent_state, op_span, &rhs, true, expr_span)
                }
            }
        }
        Operator::Bits(bits) => {
            let lhs = eval_constant(working_set, lhs)?;
            let rhs = eval_constant(working_set, rhs)?;
            match bits {
                Bits::BitAnd => lhs.bit_and(op_span, &rhs, expr_span),
                Bits::BitOr => lhs.bit_or(op_span, &rhs, expr_span),
                Bits::BitXor => lhs.bit_xor(op_span, &rhs, expr_span),
                Bits::ShiftLeft => lhs.bit_shl(op_span, &rhs, expr_span),
                Bits::ShiftRight => lhs.bit_shr(op_span, &rhs, expr_span),
            }
        }
        // Assignments change a variable, which a constant can't.
        Operator::Assignment(_) => Err(ShellError::NotAConstant { span: expr_span }),
    }
}

/// Checks that `rhs` can be compared with `older-than` or `newer-than` at parse time.
///
/// A duration on the right is counted back from the current time. Const evaluation runs while
/// the script is parsed, so it can't read the clock and refuses a duration with
/// `ShellError::NotAConstant` at `expr_span`, the span of the whole comparison.
fn check_point_in_time(rhs: &Value, expr_span: Span) -> Result<(), ShellError> {
    match rhs {
        Value::Duration { .. } => Err(ShellError::NotAConstant { span: expr_span }),
        _ => Ok(()),
    }
}
