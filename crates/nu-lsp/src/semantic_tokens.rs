use std::sync::Arc;

use lsp_textdocument::FullTextDocument;
use lsp_types::{SemanticToken, SemanticTokenType, SemanticTokens, SemanticTokensParams};
use nu_parser::{FlatShape, flatten_block_with_externs, flatten_expression};
use nu_protocol::{
    Span,
    ast::{Block, Expr, Expression, Traverse},
    engine::StateWorkingSet,
};

use crate::{LanguageServer, language::language_call, span_to_range};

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

fn token_type(token_type: SemanticTokenType) -> u32 {
    TOKEN_TYPES
        .iter()
        .position(|t| *t == token_type)
        .unwrap_or(0) as u32
}

/// Important to keep spans in increasing order,
/// since `SemanticToken`s are created by relative positions
/// to one's previous token.
fn extract_semantic_tokens_from_expression(
    expr: &Expression,
    working_set: &StateWorkingSet,
) -> Vec<(Span, u32)> {
    match &expr.expr {
        Expr::AttributeBlock(block) if matches!(&block.item.expr, Expr::Call(c) if language_call(working_set, c).is_some()) =>
        {
            let attributes = Span::new(expr.span.start, block.item.span.start);
            language_tokens(working_set, expr, |span| attributes.contains_span(span))
        }
        Expr::Call(call) => {
            if let Some(body) = language_call(working_set, call) {
                return language_tokens(working_set, expr, |span| {
                    !call.head.contains_span(span) && !body.is_some_and(|b| b.contains_span(span))
                });
            }
            let command_name = working_set.get_span_contents(call.head);
            // Exclude keywords already highlighted by tree-sitter-nu.
            if command_name.contains(&b' ')
                && !command_name.starts_with(b"export ")
                && !command_name.starts_with(b"overlay ")
            {
                vec![(call.head, 0)]
            } else {
                vec![]
            }
        }
        _ => vec![],
    }
}

/// Map a single-line flattened completion-language shape to `(Span, token_type_idx)`.
fn shape_semantic_token(
    working_set: &StateWorkingSet,
    span: Span,
    shape: &FlatShape,
) -> Option<(Span, u32)> {
    let kind = match shape {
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
    };
    (!working_set.get_span_contents(span).contains(&b'\n')).then(|| (span, token_type(kind)))
}

fn language_tokens(
    working_set: &StateWorkingSet,
    expr: &Expression,
    keep: impl Fn(Span) -> bool,
) -> Vec<(Span, u32)> {
    flatten_expression(working_set, expr)
        .into_iter()
        .filter(|(span, _)| keep(*span))
        .filter_map(|(span, shape)| shape_semantic_token(working_set, span, &shape))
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
        results.extend(
            flatten_block_with_externs(working_set, block)
                .extern_shapes
                .into_iter()
                .filter_map(|(span, shape)| shape_semantic_token(working_set, span, &shape)),
        );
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
    use crate::tests::{initialize_language_server, open, open_unchecked, result_from_message};
    use assert_json_diff::assert_json_eq;
    use lsp_server::{Connection, Message};
    use lsp_types::{
        DidCloseTextDocumentParams, TextDocumentIdentifier, Uri, WorkDoneProgressParams,
        notification::{DidCloseTextDocument, Notification},
        request::{Request, SemanticTokensFullRequest},
    };
    use lsp_types::{PartialResultParams, SemanticTokensParams};
    use nu_test_support::prelude::*;
    use rstest::rstest;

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

    #[rstest]
    #[case::internals("lsp/semantic_tokens/internals.nu", &[0, 0, 13, 0, 0, 1, 2, 10, 0, 0, 7, 15, 13, 0, 0, 0, 20, 10, 0, 0, 4, 0, 7, 0, 0, 5, 0, 12, 0, 0])]
    #[case::language("lsp/semantic_tokens/language.nu", &[0, 7, 4, 2, 0, 0, 6, 6, 1, 0, 0, 7, 2, 1, 0, 0, 11, 1, 3, 0, 0, 1, 5, 4, 0])]
    #[case::attributes("lsp/semantic_tokens/language_attributes.nu", &[1, 1, 6, 0, 0, 0, 7, 4, 0, 0, 1, 7, 3, 2, 0, 0, 5, 3, 1, 0, 1, 7, 5, 2, 0, 0, 7, 6, 1, 0, 0, 7, 2, 1, 0])]
    fn semantic_token_fixtures(#[case] fixture: &str, #[case] expected: &[u64]) {
        let (client, _recv) = initialize_language_server(None, None);
        let script = path_to_uri(FIXTURES.join(fixture));
        open_unchecked(&client, script.clone());
        assert_json_eq!(
            result_from_message(send_semantic_token_request(&client, script)),
            serde_json::json!({ "data": expected })
        );
    }

    #[test]
    fn semantic_token_declared_arguments() {
        let (client, _recv) = initialize_language_server(None, None);
        let script = path_to_uri(FIXTURES.join("lsp/semantic_tokens/declared.nu"));
        open_unchecked(&client, script.clone());
        let data: Vec<u64> = serde_json::from_value(
            result_from_message(send_semantic_token_request(&client, script))["data"].clone(),
        )
        .unwrap();
        let tokens: Vec<&[u64]> = data.chunks(5).collect();
        let call = tokens.iter().position(|t| t[0] > 0 && t[1] == 4).unwrap();
        assert_eq!(
            tokens[call..],
            [
                &[2, 4, 3, 2, 0][..],
                &[0, 3, 1, 3, 0],
                &[0, 1, 4, 2, 0],
                &[0, 4, 1, 3, 0],
                &[0, 1, 2, 6, 0]
            ]
        );
    }

    #[test]
    fn semantic_token_for_export_prefixed_custom_command() {
        let (client_connection, _recv) = initialize_language_server(None, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/semantic_tokens/export_prefixed.nu");
        let script = path_to_uri(&script);

        open(
            &client_connection,
            script.clone(),
            Some(
                "def \"exported data\" [] {}; exported data\ndef \"foo bar\" [] {}; foo bar\n"
                    .into(),
            ),
        )
        .unwrap();
        let resp = send_semantic_token_request(&client_connection, script);

        assert_json_eq!(
            result_from_message(resp),
            serde_json::json!({ "data": [0, 27, 13, 0, 0, 1, 21, 7, 0, 0] })
        );
    }

    #[test]
    fn semantic_tokens_for_closed_document() {
        let (client_connection, _recv) = initialize_language_server(None, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/semantic_tokens/internals.nu");
        let script = path_to_uri(&script);

        let expected = serde_json::json!(
        { "data": [
            // delta_line, delta_start, length, token_type, token_modifiers_bitset
            0, 0, 13, 0, 0,
            1, 2, 10, 0, 0,
            7, 15, 13, 0, 0,
            0, 20, 10, 0, 0,
            4, 0, 7, 0, 0,
            5, 0, 12, 0, 0
        ]});

        open_unchecked(&client_connection, script.clone());
        let resp = send_semantic_token_request(&client_connection, script.clone());
        assert_json_eq!(result_from_message(resp), expected.clone());

        client_connection
            .sender
            .send(Message::Notification(lsp_server::Notification::new(
                DidCloseTextDocument::METHOD.to_string(),
                DidCloseTextDocumentParams {
                    text_document: TextDocumentIdentifier {
                        uri: script.clone(),
                    },
                },
            )))
            .unwrap();

        let resp = send_semantic_token_request(&client_connection, script.clone());
        assert!(result_from_message(resp).is_null());

        // A later valid request must succeed on the same server connection.
        open_unchecked(&client_connection, script.clone());
        let resp = send_semantic_token_request(&client_connection, script);
        assert_json_eq!(result_from_message(resp), expected);
    }
}
