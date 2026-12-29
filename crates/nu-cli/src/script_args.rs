use nu_parser::{lex, parse, parse_value, unescape_unquote_string};
use nu_protocol::{
    Span, SyntaxShape, Value,
    ast::{Argument, Expr, Expression, ListItem, RecordItem},
    engine::{EngineState, StateWorkingSet},
};

/// Take the quotes off the lists, records and tables in `command_line`, the call of a script's
/// `main`, so that `nu script.nu '[a, b]'` passes a list.
///
/// The arguments are in quotes so that they can't run as code. This only changes one if its
/// parameter is declared as such a type and the text has only literal values in it.
pub(crate) fn unquote_data(working_set: &mut StateWorkingSet, mut command_line: String) -> String {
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
    working_set.parse_errors.is_empty() && is_literal(&expr)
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

#[cfg(test)]
mod tests {
    use nu_test_support::playground::Playground;
    use nu_test_support::prelude::*;
    use rstest::rstest;

    const MAIN: &str = "
        def main [
            --list(-l): list<string>
            --record: record
            --either: oneof<string, list<int>>
            --string: string
            --untyped: any
            --closures: list<closure>
            --nested: oneof<string, record>
            table?: table
            ...rest: list<int>
        ] {
            {
                list: $list, record: $record, either: $either, string: $string
                untyped: $untyped, table: $table, rest: $rest
            }
            | items {|name, value| if ($value | is-not-empty) { {$name: $value} } }
            | compact
            | reduce --fold {} {|it, all| $all | merge $it }
            | to nuon --raw
        }
    ";

    /// What `main` gets for `args`
    fn run(playground: &Playground, args: &str, inline: bool) -> Result<CompleteResult> {
        playground.file("test.nu", MAIN)?;
        let script = if inline {
            "-c (open --raw test.nu)"
        } else {
            "test.nu"
        };
        test()
            .cwd(playground.path())
            .run(format!("nu -n {script} {args} | complete"))
    }

    #[rstest]
    #[case::list("--list '[a, b]'", "{list:[a,b]}")]
    #[case::separated_by_space("--list '[a b]'", "{list:[a,b]}")]
    #[case::short_flag("-l '[a b]'", "{list:[a,b]}")]
    #[case::equals("'--list=[a b]'", "{list:[a,b]}")]
    #[case::text_is_kept("--list '[1.10 01]'", "{list:[\"1.10\",\"01\"]}")]
    #[case::record("--record '{a: 1, b: [x]}'", "{record:{a:1,b:[x]}}")]
    #[case::json("--record '{\"a\": {\"b\": null}}'", "{record:{a:{b:null}}}")]
    #[case::oneof("--either '[1 2]'", "{either:[1,2]}")]
    #[case::positionals("'[[a]; [1]]' '[1 2]' '[3]'", "{table:[[a];[1]],rest:[[1,2],[3]]}")]
    #[case::several(
        "--list '[a b]' --string '[a b]' --record '{a: 1}'",
        "{list:[a,b],record:{a:1},string:\"[a b]\"}"
    )]
    #[case::string("--string '[a, b]'", "{string:\"[a, b]\"}")]
    #[case::untyped("--untyped '[a, b]'", "{untyped:\"[a, b]\"}")]
    #[nu_test_support::test]
    #[deps(NU)]
    fn passes_data_to_scripts(
        #[case] args: &str,
        #[case] expected: &str,
        #[values(false, true)] inline: bool,
        #[ignore] playground: Playground,
    ) -> Result {
        let result = run(&playground, args, inline)?;
        assert_eq!(result.stdout.trim(), expected, "{}", result.stderr);
        Ok(())
    }

    #[test]
    #[deps(NU)]
    fn list_is_text_if_only_a_record_fits(playground: Playground) -> Result {
        let result = run(&playground, "--nested '[\"$(print INJECTED)\"]'", false)?;
        assert_eq!(result.stdout.trim(), "{}", "{}", result.stderr);
        Ok(())
    }

    #[rstest]
    #[case::subexpression("--list '[(print INJECTED)]'")]
    #[case::variable("--list '[$nu.pid]'")]
    #[case::spread("--list '[...(print INJECTED)]'")]
    #[case::interpolation("--list '[$\"(print INJECTED)\"]'")]
    #[case::after_the_list("--list '[a]; print INJECTED #]'")]
    #[case::pipe("--list '[a] | print INJECTED #]'")]
    #[case::next_line("--list \"[a]\\nprint INJECTED #]\"")]
    #[case::comment("--list '[a] #]'")]
    #[case::closure("--record '{a: {|| print INJECTED}}'")]
    #[case::record_as_closure("--closures '[{print: INJECTED}]'")]
    #[case::unclosed("--list '[a'")]
    // A list where a string is expected is a bare word, which can have code in it.
    #[case::list_as_string("--list '[[\"$(print INJECTED)\"]]'")]
    #[case::record_as_string("--list '[{a: \"(print INJECTED)\"}]'")]
    #[nu_test_support::test]
    #[deps(NU)]
    fn does_not_run_code(#[case] args: &str, #[ignore] playground: Playground) -> Result {
        let result = run(&playground, args, false)?;
        assert_contains_not("INJECTED", &result.stdout);
        assert_contains("_mismatch", &result.stderr);
        assert_eq!(result.exit_code, 1);
        Ok(())
    }
}
