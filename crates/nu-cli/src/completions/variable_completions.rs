use std::collections::HashMap;

use crate::completions::{Candidates, Context, SemanticSuggestion, taking, to_reedline_span};
use nu_protocol::{
    ENV_VARIABLE_ID, IN_VARIABLE_ID, LAST_RESULT_VAR_NAME, LAST_VARIABLE_ID, NU_VARIABLE_ID,
    SuggestionKind,
};
use reedline::Suggestion;

/// The variables in scope, and the ones every scope has.
pub(crate) fn variables(ctx: &Context) -> Candidates {
    let working_set = ctx.working_set;
    let stack = ctx.stack;
    let mut candidates = Candidates::default();
    let current_span = to_reedline_span(ctx.span, ctx.offset);

    // Variable completion (e.g: $en<tab> to complete $env)
    let mut variables = HashMap::new();
    variables.insert("$nu".into(), &NU_VARIABLE_ID);
    // `$in` is only a name worth offering where something flows in to stand for.
    if ctx.piped.is_some() || ctx.rows.is_some() || ctx.feed.is_some() {
        variables.insert("$in".into(), &IN_VARIABLE_ID);
    }
    variables.insert("$env".into(), &ENV_VARIABLE_ID);
    variables.insert(format!("${LAST_RESULT_VAR_NAME}"), &LAST_VARIABLE_ID);

    // TODO: The following can be refactored (see find_commands_by_predicate() used in
    // command_completions).
    let mut removed_overlays = vec![];
    // Working set scope vars
    for scope_frame in working_set.delta.scope.iter().rev() {
        for overlay_frame in scope_frame.active_overlays(&mut removed_overlays).rev() {
            for (name, var_id) in &overlay_frame.vars {
                if !stack.parent_deletions.contains(var_id) && !stack.deletions.contains(var_id) {
                    let name = String::from_utf8_lossy(name).into_owned();
                    variables.insert(name, var_id);
                }
            }
        }
    }
    // Permanent state vars
    // for scope in &self.engine_state.scope {
    for overlay_frame in working_set
        .permanent_state
        .active_overlays(&removed_overlays)
        .rev()
    {
        for (name, var_id) in &overlay_frame.vars {
            if !stack.parent_deletions.contains(var_id) && !stack.deletions.contains(var_id) {
                let name = String::from_utf8_lossy(name).into_owned();
                variables.insert(name, var_id);
            }
        }
    }

    for (name, var_id) in variables {
        let ty = &working_set.get_variable(*var_id).ty;
        candidates.push(SemanticSuggestion {
            suggestion: Suggestion {
                value: name,
                span: current_span,
                description: Some(ty.to_string()),
                append_whitespace: !taking::has_members(ty),
                ..Suggestion::default()
            },
            kind: Some(SuggestionKind::Variable),
            ..Default::default()
        });
    }

    candidates
}
