//! The examples of the command at the cursor, to take in place of what is typed of it: what
//! `examples_menu` lists.

use super::{
    Detail, SemanticSuggestion, command_help,
    on_demand::{OnDemand, Wait, with_modules},
    taking,
};
use nu_protocol::{
    DeclId, Span,
    ast::{Expr, Traverse},
    engine::{EngineState, StateWorkingSet},
};
use reedline::{Completer, CompletionResult, Opening, Suggestion};
use std::sync::Arc;

pub(crate) struct ExamplesCompleter {
    engine_state: Arc<EngineState>,
    on_demand: Arc<OnDemand>,
}

impl ExamplesCompleter {
    pub(crate) fn new(engine_state: Arc<EngineState>) -> Self {
        Self {
            on_demand: OnDemand::of_session(&engine_state),
            engine_state,
        }
    }

    fn examples(&self, line: &str) -> Vec<SemanticSuggestion> {
        let engine_state = with_modules(Some(&self.on_demand), &self.engine_state, line, Wait::Yes);
        let Some((command, start)) = command_at_end(&engine_state, line) else {
            return Vec::new();
        };
        let (before, typed) = line.split_at(start);
        let input = before.trim_end().strip_suffix('|').map(str::trim);
        let span = reedline::Span::new(start, line.len());
        command_help::to_take(&engine_state, command, input, typed)
            .map(|sample| {
                let blank = taking::next_placeholder(&sample.code);
                let (value, opening) = match blank {
                    Some(Opening { text, .. }) => {
                        let rest = sample.code[text.len()..].to_owned();
                        (
                            text,
                            Some(Opening {
                                text: rest,
                                cursor: 0,
                            }),
                        )
                    }
                    None => (sample.code.clone(), None),
                };
                SemanticSuggestion {
                    suggestion: Suggestion {
                        value,
                        opening,
                        display_override: Some(sample.code),
                        description: Some(sample.description).filter(|said| !said.is_empty()),
                        span,
                        ..Suggestion::default()
                    },
                    detail: Detail {
                        preview: sample.result,
                        ..Detail::default()
                    },
                    ..SemanticSuggestion::default()
                }
            })
            .collect()
    }
}

/// The innermost command that `line` ends in, and where in `line` it starts. A name that is still
/// being typed stands for the shortest one it begins.
fn command_at_end(engine_state: &EngineState, line: &str) -> Option<(DeclId, usize)> {
    let mut ws = StateWorkingSet::for_editing(engine_state);
    let offset = ws.next_span_start();
    let block = nu_parser::parse(&mut ws, None, line.as_bytes(), false);
    let mut calls: Vec<(Span, Option<DeclId>)> = Vec::new();
    let call = |expr: &nu_protocol::ast::Expression| match &expr.expr {
        Expr::Call(call) => vec![(expr.span, Some(call.decl_id))],
        Expr::ExternalCall(..) | Expr::Garbage => vec![(expr.span, None)],
        _ => Vec::new(),
    };
    block.flat_map(&ws, &call, &mut calls);
    let ends_the_line = |span: &Span| {
        (line.get(span.end.checked_sub(offset)?..)).map(|rest| rest.trim().is_empty())
    };
    let (span, decl) = (calls.into_iter())
        .filter(|(span, _)| ends_the_line(span) == Some(true))
        .max_by_key(|(span, decl)| (span.start, decl.is_some()))?;
    let start = span.start.checked_sub(offset)?;
    let typed = line.get(start..)?.trim_start_matches('^');
    let begun = || {
        ws.find_commands_by_predicate(|name| name.starts_with(typed.as_bytes()), true)
            .into_iter()
            .min_by(|(_, a, ..), (_, b, ..)| (a.len(), a).cmp(&(b.len(), b)))
            .map(|(id, ..)| id)
    };
    Some((decl.or_else(begun)?, start))
}

impl Completer for ExamplesCompleter {
    fn complete(&mut self, line: &str, pos: usize) -> CompletionResult {
        let line = &line[..line.floor_char_boundary(pos.min(line.len()))];
        let config = self.engine_state.get_config();
        let kinds = super::Kinds::new(config);
        CompletionResult::fresh(
            (self.examples(line).into_iter())
                .map(|item| item.into_suggestion(&kinds, config))
                .collect::<Vec<_>>(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{super::preview::test_engine, *};
    use rstest::rstest;

    /// The first example that is offered at the end of `line`, and what taking it leaves, the
    /// cursor at `⌶`.
    #[rstest]
    #[case::for_the_input("[[a]; [1]] | tally ", "[[a]; [1]] | tally rows⌶")]
    #[case::for_another("'x' | tally", "'x' | tally text⌶")]
    #[case::with_its_own_input("tal", "'y' | tally text⌶")]
    #[case::at_its_first_blank("1 | fill", "1 | fill --with ⌶<text> <width>")]
    #[case::in_a_closure("ls | each { fill ", "ls | each { fill --with ⌶<text> <width>")]
    fn an_example_is_taken_for_what_is_typed(#[case] line: &str, #[case] after: &str) {
        let (engine, ..) = test_engine(
            r#"
            @example "text" { 'y' | tally text }
            @example "rows" { [[b]; [2]] | tally rows }
            def tally [...x] {}
            @example "pad" "fill --with <text> <width>"
            def fill [...x, --with: string] {}
        "#,
        );
        let mut examples = ExamplesCompleter::new(Arc::new(engine));
        let offered = examples.complete(line, line.len());
        let first = &offered.suggestions()[0];
        let (edit, cursor) = reedline::menu_functions::taking(first, line, line.len(), None);
        let mut taken = line.to_owned();
        taken.replace_range(edit.span.start..edit.span.end, &edit.text);
        taken.insert(cursor, '⌶');
        assert_eq!(taken, after);
    }
}
