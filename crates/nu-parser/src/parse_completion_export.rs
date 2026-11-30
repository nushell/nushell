use std::collections::HashMap;
use std::sync::Arc;

use nu_completion::{Grammar, Spec};
use nu_protocol::{
    CompiledCompletion, CompletionExport, CompletionExportId, ParseError, Span, Type,
    ast::{Call, Expr, Expression, Pipeline},
    engine::StateWorkingSet,
};

use crate::{LiteCommand, parse_helpers::garbage_pipeline};

/// Collect all visible `export syntax` grammars from `working_set`.
pub fn visible_grammars(working_set: &StateWorkingSet) -> HashMap<String, Arc<Grammar>> {
    let mut map = HashMap::new();
    for (_, id) in working_set.all_completion_exports() {
        let export = working_set.get_completion_export(id);
        if let Some(grammar) = export.as_syntax() {
            map.insert(export.name.clone(), Arc::clone(grammar));
        }
    }
    map
}

/// Parse `export complete ...` or `export syntax ...` into a compiled [`CompletionExport`].
///
/// The declaration is registered in `working_set` and returned alongside a no-op keyword call
/// so both block-level (`export complete ...`) and module-level (`module m { export complete ... }`)
/// parsing work uniformly.
pub fn parse_completion_export(
    working_set: &mut StateWorkingSet,
    lite_command: &LiteCommand,
) -> (Pipeline, Option<(Vec<u8>, CompletionExportId)>) {
    let spans = lite_command.command_parts();
    if spans.len() < 3 {
        let span = Span::concat(spans);
        working_set.error(ParseError::LabeledError(
            "Incomplete completion export".into(),
            "expected a name and specification body".into(),
            span,
        ));
        return (garbage_pipeline(working_set, spans), None);
    }

    let kind_bytes = working_set.get_span_contents(spans[1]);
    let full_name = match kind_bytes {
        b"complete" => "export complete",
        b"syntax" => "export syntax",
        _ => {
            working_set.error(ParseError::UnknownState(
                "internal error: unexpected completion export keyword".into(),
                spans[1],
            ));
            return (garbage_pipeline(working_set, spans), None);
        }
    };

    let Some(last_span) = spans.last().copied() else {
        return (garbage_pipeline(working_set, spans), None);
    };
    let full_span = Span::new(spans[0].start, last_span.end);
    let body_span = Span::new(spans[1].start, last_span.end);
    let raw = working_set.get_span_contents(body_span);
    let Ok(src) = std::str::from_utf8(raw) else {
        working_set.error(ParseError::NonUtf8(body_span));
        return (garbage_pipeline(working_set, spans), None);
    };

    let compiled_result = if kind_bytes == b"syntax" {
        Grammar::parse(src).map(|grammar| {
            let name = grammar.name().to_owned();
            (name, CompiledCompletion::Syntax(Arc::new(grammar)))
        })
    } else {
        let grammars = visible_grammars(working_set);
        let lookup = |name: &str| grammars.get(name).cloned();
        Spec::parse(src, &lookup).map(|spec| {
            let name = spec.route().join(" ");
            (name, CompiledCompletion::Spec(Arc::new(spec)))
        })
    };

    let (name, compiled) = match compiled_result {
        Ok(pair) => pair,
        Err(diag) => {
            let err_start = (body_span.start + diag.at.start).min(body_span.end);
            let err_end = (body_span.start + diag.at.end).clamp(err_start, body_span.end);
            working_set.error(ParseError::LabeledError(
                format!("Invalid `{full_name}` declaration"),
                diag.message,
                Span::new(err_start, err_end),
            ));
            return (garbage_pipeline(working_set, spans), None);
        }
    };

    let key = name.as_bytes().to_vec();
    let id = working_set.add_completion_export(CompletionExport {
        name,
        span: full_span,
        compiled,
    });

    let mut call = Call::new(Span::new(spans[0].start, spans[1].end));
    if let Some(decl_id) = working_set.find_decl(full_name.as_bytes()) {
        call.decl_id = decl_id;
    }

    let pipeline = Pipeline::from_vec(vec![Expression::new(
        working_set,
        Expr::Call(Box::new(call)),
        full_span,
        Type::Nothing,
    )]);

    (pipeline, Some((key, id)))
}
