use crate::{
    lex::lex,
    parser::{parse, parse_value, unescape_unquote_string},
};
use nu_protocol::{
    Span, SyntaxShape, Type, Value,
    ast::{Argument, Expr, Expression, ListItem, RecordItem},
    engine::{EngineState, StateWorkingSet},
};

/// Take the quotes off the lists, records and tables in `command_line`, the call of a script's
/// `main`, so that `nu script.nu '[a, b]'` passes a list.
///
/// [`escape_for_script_arg`](crate::escape_for_script_arg) puts the arguments in quotes so that
/// they can't run as code. This only changes one if its
/// parameter is declared as such a type and the text has only literal values in it.
pub fn unquote_data(working_set: &mut StateWorkingSet, mut command_line: String) -> String {
    let error_count = working_set.parse_errors.len();
    let warning_count = working_set.parse_warnings.len();
    let compile_error_count = working_set.compile_errors.len();
    let block = parse(working_set, None, command_line.as_bytes(), false);
    working_set.parse_errors.truncate(error_count);
    working_set.parse_warnings.truncate(warning_count);
    working_set.compile_errors.truncate(compile_error_count);

    let Some(Expr::Call(call)) = block
        .pipelines
        .first()
        .and_then(|pipeline| pipeline.elements.first())
        .map(|element| &element.expr.expr)
    else {
        return command_line;
    };
    let signature = working_set.get_signature_shared(call.decl_id);

    let mut positionals = 0;
    let mut data = vec![];
    for argument in &call.arguments {
        let (shape, expr) = match argument {
            Argument::Positional(expr) => {
                positionals += 1;
                let arg = signature.get_positional(positionals - 1);
                (arg.map(|arg| arg.shape.clone()), expr)
            }
            Argument::Named((long, short, Some(expr))) => {
                let short = short.as_ref().and_then(|short| short.item.chars().next());
                let flag = signature
                    .get_long_flag(&long.item)
                    .or_else(|| signature.get_short_flag(short?));
                (flag.and_then(|flag| flag.arg), expr)
            }
            _ => continue,
        };
        let Some(shape) = shape.filter(takes_data) else {
            continue;
        };
        let quoted = working_set.get_span_contents(expr.span);
        if !quoted.starts_with(b"\"") {
            continue;
        }
        let (text, error) = unescape_unquote_string(quoted, expr.span);
        if error.is_none() && is_data(&text, &shape) {
            // The call is at the start of the line.
            let start = expr.span.start - call.head.start;
            data.push((start..start + quoted.len(), text));
        }
    }

    // From the end, so that the other positions stay right
    data.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    for (range, text) in data {
        command_line.replace_range(range, &text);
    }
    command_line
}

/// Whether a list, record or table can be passed for `shape`.
fn takes_data(shape: &SyntaxShape) -> bool {
    match shape {
        SyntaxShape::List(_) | SyntaxShape::Record(_) | SyntaxShape::Table(_) => true,
        SyntaxShape::OneOf(shapes) => shapes.iter().any(takes_data),
        _ => false,
    }
}

/// Whether `text` is one list, record or table for `shape` that only has literal values in it.
///
/// It is parsed without any commands, so that nothing can run while it is checked either.
fn is_data(text: &str, shape: &SyntaxShape) -> bool {
    if !text.starts_with(['[', '{']) {
        return false;
    }
    // More than one token would be code after the list, or a comment that hides other arguments.
    let (tokens, error) = lex(text.as_bytes(), 0, &[], &[], false);
    let is_one_token =
        matches!(tokens.as_slice(), [token] if token.span == Span::new(0, text.len()));
    if error.is_some() || !is_one_token {
        return false;
    }

    let mut engine_state = EngineState::new();
    // Needed to parse paths
    engine_state.add_env_var("PWD".into(), Value::string("", Span::unknown()));
    let mut working_set = StateWorkingSet::new(&engine_state);
    let file_id = working_set.add_file("argument", text.as_bytes());
    let span = working_set.get_span_for_file(file_id);
    let expr = parse_value(&mut working_set, span, shape, None);
    // A `oneof` can also take the text as a glob or a path. Those are expanded, so they need the
    // quotes.
    working_set.parse_errors.is_empty()
        && matches!(expr.ty, Type::List(_) | Type::Record(_) | Type::Table(_))
        && is_literal(&expr)
}

/// Whether `expr` is a value that is written out, with nothing in it to evaluate.
fn is_literal(expr: &Expression) -> bool {
    match &expr.expr {
        Expr::Bool(_)
        | Expr::Int(_)
        | Expr::Float(_)
        | Expr::Binary(_)
        | Expr::DateTime(_)
        | Expr::ValueWithUnit(_)
        | Expr::String(_)
        | Expr::RawString(_)
        | Expr::Filepath(..)
        | Expr::Directory(..)
        | Expr::GlobPattern(..)
        | Expr::CellPath(_)
        | Expr::Nothing => true,
        Expr::Range(range) => [&range.from, &range.next, &range.to]
            .into_iter()
            .flatten()
            .all(is_literal),
        Expr::List(items) => items
            .iter()
            .all(|item| matches!(item, ListItem::Item(expr) if is_literal(expr))),
        Expr::Table(table) => {
            table.columns.iter().all(is_literal) && table.rows.iter().flatten().all(is_literal)
        }
        Expr::Record(items) => items.iter().all(|item| {
            matches!(item, RecordItem::Pair(key, value) if is_literal(key) && is_literal(value))
        }),
        Expr::FullCellPath(path) => path.tail.is_empty() && is_literal(&path.head),
        _ => false,
    }
}
