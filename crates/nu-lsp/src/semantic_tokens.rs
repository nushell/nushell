use std::sync::Arc;

use lsp_textdocument::FullTextDocument;
use lsp_types::{SemanticToken, SemanticTokenType, SemanticTokens, SemanticTokensParams};
use nu_parser::{FlatShape, flatten_block_with_externs, flatten_expression};
use nu_protocol::{
    Span,
    ast::{Block, Call, Expr, Expression, Traverse},
    engine::StateWorkingSet,
};

use crate::{LanguageServer, span_to_range};

/// The token types of the legend, by index.
pub(crate) const TOKEN_TYPES: [SemanticTokenType; 7] = [
    SemanticTokenType::FUNCTION,
    SemanticTokenType::PARAMETER,
    SemanticTokenType::STRING,
    SemanticTokenType::OPERATOR,
    SemanticTokenType::KEYWORD,
    SemanticTokenType::VARIABLE,
    SemanticTokenType::NUMBER,
];

/// The index in [`TOKEN_TYPES`] of `token_type`.
fn token_type(token_type: SemanticTokenType) -> u32 {
    TOKEN_TYPES
        .iter()
        .position(|t| *t == token_type)
        .unwrap_or(0) as u32
}

/// Important to keep spans in increasing order,
/// since `SemanticToken`s are created by relative positions
/// to one's previous token
///
/// Currently supported types:
/// 1. internal command names with space
/// 2. the parts of the completion language in an `extern` or a `type`: flags, literals,
///    operators, sources and back-references
///
/// The pieces of the arguments of calls whose externs are written in the completion language
/// come from [`nu_parser::flatten_block_with_externs`].
fn extract_semantic_tokens_from_expression(
    expr: &Expression,
    working_set: &StateWorkingSet,
) -> Vec<(Span, u32)> {
    match &expr.expr {
        // The attributes of a language extern name its flags and providers. The extern itself
        // is visited on its own, so only the attributes are taken here.
        Expr::AttributeBlock(block) => match &block.item.expr {
            Expr::Call(call) if language_call(working_set, call).is_some() => {
                let attributes = Span::new(expr.span.start, block.item.span.start);
                language_tokens(working_set, expr, |span| attributes.contains_span(span))
            }
            _ => vec![],
        },
        Expr::Call(call) => {
            let command_name = working_set.get_span_contents(call.head);
            if let Some(body) = language_call(working_set, call) {
                // The keyword is left to the editor's grammar, the body to the traversal.
                return language_tokens(working_set, expr, |span| {
                    !call.head.contains_span(span) && !body.is_some_and(|b| b.contains_span(span))
                });
            }
            // Exclude some keywords that are supposed to be already highlighted properly,
            // e.g. by tree-sitter-nu
            if command_name.contains(&b' ')
                && !command_name.starts_with(b"export")
                && !command_name.starts_with(b"overlay")
            {
                vec![(call.head, 0)]
            } else {
                vec![]
            }
        }
        _ => vec![],
    }
}

/// Whether `call` is an `extern` or a `type` written in the completion language, and if so the
/// span of the extern's body block, if it has one.
fn language_call(working_set: &StateWorkingSet, call: &Call) -> Option<Option<Span>> {
    let name = working_set.get_decl(call.decl_id).name();
    match name.strip_prefix("export ").unwrap_or(name) {
        "extern" => call
            .positional_iter()
            .any(|e| matches!(&e.expr, Expr::ExternSignature(_)))
            .then(|| {
                call.positional_iter()
                    .find(|e| matches!(e.expr, Expr::Block(_) | Expr::Closure(_)))
                    .map(|e| e.span)
            }),
        "type" => call
            .positional_iter()
            .any(|e| match &e.expr {
                Expr::Keyword(keyword) => match &keyword.expr.expr {
                    Expr::TypeAlias(id) => working_set
                        .get_type_alias(*id)
                        .shape
                        .has_completion_syntax(),
                    _ => false,
                },
                _ => false,
            })
            .then_some(None),
        _ => None,
    }
}

/// Map a flattened completion-language shape to its LSP semantic token type.
fn shape_token_type(shape: &FlatShape) -> Option<SemanticTokenType> {
    Some(match shape {
        FlatShape::Flag => SemanticTokenType::PARAMETER,
        FlatShape::String | FlatShape::Filepath | FlatShape::Directory | FlatShape::Bool => {
            SemanticTokenType::STRING
        }
        FlatShape::Operator | FlatShape::Pipe => SemanticTokenType::OPERATOR,
        FlatShape::InternalCall(_) | FlatShape::External(_) | FlatShape::Subcommand => {
            SemanticTokenType::FUNCTION
        }
        FlatShape::Keyword => SemanticTokenType::KEYWORD,
        FlatShape::Variable(_) | FlatShape::Literal => SemanticTokenType::VARIABLE,
        FlatShape::Int => SemanticTokenType::NUMBER,
        _ => return None,
    })
}

/// The tokens of the parts of the completion language `expr` flattens to, those whose spans
/// `keep` accepts.
fn language_tokens(
    working_set: &StateWorkingSet,
    expr: &Expression,
    keep: impl Fn(Span) -> bool,
) -> Vec<(Span, u32)> {
    (flatten_expression(working_set, expr).into_iter())
        .filter(|(span, _)| keep(*span))
        .filter_map(|(span, shape)| {
            let kind = shape_token_type(&shape)?;
            // A token stays on one line; the parts that span lines are names' gaps.
            let multiline = working_set.get_span_contents(span).contains(&b'\n');
            (!multiline).then(|| (span, token_type(kind)))
        })
        .collect()
}

impl LanguageServer {
    pub(crate) fn get_semantic_tokens(
        &mut self,
        params: &SemanticTokensParams,
    ) -> Option<SemanticTokens> {
        self.semantic_tokens
            .get(&params.text_document.uri)
            .map(|vec| SemanticTokens {
                result_id: None,
                data: vec.clone(),
            })
    }

    pub(crate) fn extract_semantic_tokens(
        working_set: &StateWorkingSet,
        block: &Arc<Block>,
        offset: usize,
        file: &FullTextDocument,
    ) -> Vec<SemanticToken> {
        let mut results = Vec::new();
        let closure = |e| extract_semantic_tokens_from_expression(e, working_set);
        block.flat_map(working_set, &closure, &mut results);
        let flattened = flatten_block_with_externs(working_set, block);
        results.extend(
            flattened
                .extern_shapes
                .into_iter()
                .filter_map(|(span, shape)| {
                    let kind = shape_token_type(&shape)?;
                    let multiline = working_set.get_span_contents(span).contains(&b'\n');
                    (!multiline).then(|| (span, token_type(kind)))
                }),
        );
        // In order, and one token for a piece of text: the first found.
        results.sort_by_key(|(span, _)| span.start);
        let mut seen_to = 0;
        results.retain(|(span, _)| {
            let fresh = span.start >= seen_to;
            seen_to = seen_to.max(span.end);
            fresh
        });
        let mut last_token_line = 0;
        let mut last_token_char = 0;
        let mut last_span = Span::unknown();
        let mut tokens = vec![];
        for (sp, token_type) in results {
            let range = span_to_range(&sp, file, offset);
            // shouldn't happen
            if sp < last_span {
                continue;
            }
            let mut delta_start = range.start.character;
            if range.end.line == last_token_line {
                delta_start -= last_token_char;
            }
            tokens.push(SemanticToken {
                delta_start,
                delta_line: range.end.line.saturating_sub(last_token_line),
                length: range.end.character.saturating_sub(range.start.character),
                token_type,
                token_modifiers_bitset: 0,
            });
            last_span = sp;
            last_token_line = range.end.line;
            last_token_char = range.start.character;
        }
        tokens
    }
}

#[cfg(test)]
mod tests {
    use crate::path_to_uri;
    use crate::tests::{initialize_language_server, open_unchecked, result_from_message};
    use assert_json_diff::assert_json_eq;
    use lsp_server::{Connection, Message};
    use lsp_types::{PartialResultParams, SemanticTokensParams};
    use lsp_types::{
        TextDocumentIdentifier, Uri, WorkDoneProgressParams,
        request::{Request, SemanticTokensFullRequest},
    };
    use nu_test_support::prelude::*;

    fn send_semantic_token_request(client_connection: &Connection, uri: Uri) -> Message {
        client_connection
            .sender
            .send(Message::Request(lsp_server::Request {
                id: 1.into(),
                method: SemanticTokensFullRequest::METHOD.to_string(),
                params: serde_json::to_value(SemanticTokensParams {
                    text_document: TextDocumentIdentifier { uri },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                })
                .unwrap(),
            }))
            .unwrap();
        client_connection
            .receiver
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
    }

    /// An extern written in the completion language is tokenized by its parts: the route as a
    /// string, flags as parameters, `@` as an operator and a builtin source as a keyword.
    #[test]
    fn semantic_token_completion_language() {
        let (client_connection, _recv) = initialize_language_server(None, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/semantic_tokens/language.nu");
        let script = path_to_uri(&script);

        open_unchecked(&client_connection, script.clone());
        let resp = send_semantic_token_request(&client_connection, script);

        assert_json_eq!(
            result_from_message(resp),
            serde_json::json!(
            { "data": [
                // delta_line, delta_start, length, token_type, token_modifiers_bitset
                0, 7, 4, 2, 0,
                0, 6, 6, 1, 0,
                0, 7, 2, 1, 0,
                0, 11, 1, 3, 0,
                0, 1, 5, 4, 0
            ]})
        );
    }

    /// Attributes and all `extern` declarations are tokenized uniformly (`@expand` and the
    /// provider it names are functions, route names strings, flags parameters); a plain type
    /// alias stays out of completion-language highlighting.
    #[test]
    fn semantic_token_language_attributes() {
        let (client_connection, _recv) = initialize_language_server(None, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/semantic_tokens/language_attributes.nu");
        let script = path_to_uri(&script);

        open_unchecked(&client_connection, script.clone());
        let resp = send_semantic_token_request(&client_connection, script);

        assert_json_eq!(
            result_from_message(resp),
            serde_json::json!(
            { "data": [
                // delta_line, delta_start, length, token_type, token_modifiers_bitset
                1, 1, 6, 0, 0,
                0, 7, 4, 0, 0,
                1, 7, 3, 2, 0,
                0, 5, 3, 1, 0,
                1, 7, 5, 2, 0,
                0, 7, 6, 1, 0,
                0, 7, 2, 1, 0
            ]})
        );
    }

    /// The arguments of a call of a declared extern are tokenized by their pieces: `ssh
    /// bob@host:22` gives a user, `@`, a host, `:` and a port.
    #[test]
    fn semantic_token_declared_arguments() {
        let (client_connection, _recv) = initialize_language_server(None, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/semantic_tokens/declared.nu");
        let script = path_to_uri(&script);

        open_unchecked(&client_connection, script.clone());
        let resp = send_semantic_token_request(&client_connection, script);
        let data: Vec<u64> =
            serde_json::from_value(result_from_message(resp)["data"].clone()).expect("token data");
        let tokens: Vec<&[u64]> = data.chunks(5).collect();
        // From the call's line on: delta_line, delta_start, length, token_type, modifiers.
        let call = (tokens.iter())
            .position(|token| token[0] > 0 && token[1] == 4)
            .expect("the call's tokens");
        assert_eq!(
            tokens[call..],
            [
                &[2, 4, 3, 2, 0][..],
                &[0, 3, 1, 3, 0],
                &[0, 1, 4, 2, 0],
                &[0, 4, 1, 3, 0],
                &[0, 1, 2, 6, 0],
            ]
        );
    }

    #[test]
    fn semantic_token_internals() {
        let (client_connection, _recv) = initialize_language_server(None, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/semantic_tokens/internals.nu");
        let script = path_to_uri(&script);

        open_unchecked(&client_connection, script.clone());
        let resp = send_semantic_token_request(&client_connection, script);

        assert_json_eq!(
            result_from_message(resp),
            serde_json::json!(
            { "data": [
                // delta_line, delta_start, length, token_type, token_modifiers_bitset
                0, 0, 13, 0, 0,
                1, 2, 10, 0, 0,
                7, 15, 13, 0, 0,
                0, 20, 10, 0, 0,
                4, 0, 7, 0, 0,
                5, 0, 12, 0, 0
            ]})
        );
    }
}
