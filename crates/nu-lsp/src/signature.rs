use lsp_types::{
    Documentation, MarkupContent, MarkupKind, ParameterInformation, SignatureHelp,
    SignatureHelpParams, SignatureInformation,
};
use nu_cli::{SignatureLabel, find_active_call};
use nu_protocol::{Flag, PositionalArg, Signature, SyntaxShape, Value, engine::StateWorkingSet};

use crate::{LanguageServer, uri_to_file_path_or_virtual};
use std::fmt::Write;

pub(crate) fn display_flag(flag: &Flag, verbitam: bool) -> String {
    let md_backtick = if verbitam { "`" } else { "" };
    let mut text = String::new();
    if let Some(short_flag) = flag.short {
        write!(text, "{md_backtick}-{short_flag}{md_backtick}")
            .expect("writing to a String is infallible");
    }
    if let Some(long) = flag.long_name() {
        if flag.short.is_some() {
            text.push_str(", ");
        }
        write!(text, "{md_backtick}--{long}{md_backtick}")
            .expect("writing to a String is infallible");
    }
    text
}

pub(crate) fn doc_for_arg(
    syntax_shape: Option<SyntaxShape>,
    desc: String,
    default_value: Option<Value>,
    optional: bool,
) -> String {
    let mut text = String::new();
    if let Some(mut shape) = syntax_shape {
        if let SyntaxShape::Keyword(_, inner_shape) = shape {
            shape = *inner_shape;
        }
        write!(text, ": `<{shape}>`").expect("writing to a String is infallible");
    }
    if !(desc.is_empty() && default_value.is_none()) || optional {
        text.push_str(" -")
    };
    if !desc.is_empty() {
        write!(text, " {desc}").expect("writing to a String is infallible");
    };
    if let Some(value) = default_value.as_ref().and_then(|v| v.coerce_str().ok()) {
        write!(
            text,
            " ({}default: `{value}`)",
            if optional { "optional, " } else { "" }
        )
        .expect("writing to a String is infallible");
    } else if optional {
        text.push_str(" (optional)");
    }
    text
}

pub(crate) fn get_signature_label(signature: &Signature, indent: bool) -> String {
    let label = SignatureLabel::new(signature);
    if indent {
        format!("  {label}")
    } else {
        label.to_string()
    }
}

impl LanguageServer {
    pub(crate) fn get_signature_help(
        &mut self,
        params: &SignatureHelpParams,
    ) -> Option<SignatureHelp> {
        let path_uri = &params.text_document_position_params.text_document.uri;
        let docs = self.docs.lock().ok()?;
        let file = docs.get_document(path_uri)?;
        let file_text = file.get_content(None).to_owned();
        let location = file_text.floor_char_boundary(
            (file.offset_at(params.text_document_position_params.position) as usize)
                .min(file_text.len()),
        );
        drop(docs);

        let engine_state = self.new_engine_state(Some(path_uri));
        let mut working_set = StateWorkingSet::for_editing(&engine_state);

        // NOTE: in case the cursor is at the end of the call expression
        let need_placeholder = file_text[..location]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace);
        let file_path = uri_to_file_path_or_virtual(path_uri);
        let filename = if need_placeholder {
            "lsp_signature_helper_temp_file"
        } else {
            file_path.to_str()?
        };

        let block = if need_placeholder {
            nu_parser::parse(
                &mut working_set,
                Some(filename),
                format!(
                    "{}a{}",
                    file_text.get(..location).unwrap_or_default(),
                    file_text.get(location..).unwrap_or_default()
                )
                .as_bytes(),
                false,
            )
        } else {
            nu_parser::parse(
                &mut working_set,
                Some(filename),
                file_text.as_bytes(),
                false,
            )
        };
        let span = working_set.get_span_for_filename(filename)?;

        let pos_to_search = location.saturating_add(span.start).saturating_sub(1);
        let active_call = find_active_call(&block, &working_set, pos_to_search, false)?;
        let decl = working_set.get_decl(active_call.call.decl_id);
        let active_signature = decl.signature().for_help(decl.command_type());
        let label = get_signature_label(&active_signature, false);

        let mut position = active_call.positionals_before(pos_to_search + 1);
        // A keyword can skip an optional argument, as in `try {} finally {}`.
        if let Some((keyword, _)) = active_call
            .call
            .positional_iter()
            .nth(position)
            .and_then(|arg| arg.as_keyword_with_name())
            && let Some(index) = active_signature
                .optional_positional
                .iter()
                .position(|arg| matches!(&arg.shape, SyntaxShape::Keyword(kw, _) if kw == keyword))
        {
            // A recovery node for an incomplete keyword can name an earlier option.
            position = position.max(active_signature.required_positional.len() + index);
        }

        let str_to_doc = |s: String| {
            Some(Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value: s,
            }))
        };
        let arg_to_param_info = |arg: PositionalArg, optional: bool| ParameterInformation {
            label: lsp_types::ParameterLabel::Simple(arg.name),
            documentation: str_to_doc(doc_for_arg(
                Some(arg.shape),
                arg.desc,
                arg.default_value,
                optional,
            )),
        };
        let flag_to_param_info = |flag: Flag| ParameterInformation {
            label: lsp_types::ParameterLabel::Simple(display_flag(&flag, false)),
            documentation: str_to_doc(doc_for_arg(flag.arg, flag.desc, flag.default_value, false)),
        };

        // positional args
        let mut parameters: Vec<ParameterInformation> = active_signature
            .required_positional
            .into_iter()
            .map(|arg| arg_to_param_info(arg, false))
            .chain(
                active_signature
                    .optional_positional
                    .into_iter()
                    .map(|arg| arg_to_param_info(arg, true)),
            )
            .collect();
        if let Some(rest_arg) = active_signature.rest_positional {
            parameters.push(arg_to_param_info(rest_arg, false));
        }

        let max_idx = parameters.len().saturating_sub(1) as u32;
        let active_parameter = Some((position as u32).min(max_idx));
        // also include flags in the end, just for documentation
        parameters.extend(active_signature.named.into_iter().map(flag_to_param_info));

        Some(SignatureHelp {
            signatures: vec![SignatureInformation {
                label,
                documentation: str_to_doc(active_signature.description),
                parameters: Some(parameters),
                active_parameter,
            }],
            active_signature: Some(0),
            active_parameter,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::path_to_uri;
    use crate::tests::{initialize_language_server, open_unchecked, result_from_message};
    use assert_json_diff::assert_json_include;
    use lsp_server::{Connection, Message};
    use lsp_types::{Position, SignatureHelpParams, TextDocumentPositionParams};
    use lsp_types::{
        TextDocumentIdentifier, Uri, WorkDoneProgressParams,
        request::{Request, SignatureHelpRequest},
    };
    use nu_test_support::prelude::*;
    use rstest::rstest;

    fn send_signature_help_request(
        client_connection: &Connection,
        uri: Uri,
        line: u32,
        character: u32,
    ) -> Message {
        client_connection
            .sender
            .send(Message::Request(lsp_server::Request {
                id: 1.into(),
                method: SignatureHelpRequest::METHOD.to_string(),
                params: serde_json::to_value(SignatureHelpParams {
                    text_document_position_params: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: Position { line, character },
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    context: None,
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
    #[case::str_substring_pos_15(
        None,
        (0, 15),
        serde_json::json!({
            "signatures": [{
                "label": "str substring {flags} <range> ...(rest)",
                "parameters": [ ],
                "activeParameter": 0
            }],
            "activeSignature": 0
        })
    )]
    #[case::str_substring_pos_17(
        None,
        (0, 17),
        serde_json::json!({ "signatures": [{ "activeParameter": 0 }], "activeSignature": 0 })
    )]
    #[case::str_substring_pos_18(
        None,
        (0, 18),
        serde_json::json!({ "signatures": [{ "activeParameter": 1 }], "activeSignature": 0 })
    )]
    #[case::str_substring_pos_22(
        None,
        (0, 22),
        serde_json::json!({ "signatures": [{ "activeParameter": 1 }], "activeSignature": 0 })
    )]
    #[case::str_substring_line_7(
        None,
        (7, 0),
        serde_json::json!({ "signatures": [{
            "label": "str substring {flags} <range> ...(rest)",
            "activeParameter": 1
        }]})
    )]
    #[case::str_substring_line_4(
        None,
        (4, 0),
        serde_json::json!({ "signatures": [{
            "label": "str substring {flags} <range> ...(rest)",
            "activeParameter": 0
        }]})
    )]
    #[case::echo_command(
        None,
        (16, 6),
        serde_json::json!({ "signatures": [{
            "label": "echo {flags} ...(rest)",
            "activeParameter": 0
        }]})
    )]
    #[case::name_of_a_nested_command(
        None,
        (17, 9),
        serde_json::json!({ "signatures": [{
            "label": "echo {flags} ...(rest)",
            "activeParameter": 0
        }]})
    )]
    #[case::try_finally_without_catch(
        None,
        (18, 16),
        serde_json::json!({ "signatures": [{ "activeParameter": 2 }], "activeSignature": 0 })
    )]
    #[case::try_incomplete_keyword_after_catch(
        None,
        (19, 19),
        serde_json::json!({ "signatures": [{ "activeParameter": 2 }], "activeSignature": 0 })
    )]
    #[case::custom_command_foo_bar(
        Some(r#"export def "foo bar" [
    p1: int
    p2: string, # doc
    p3?: int = 1
] {}"#),
        (9, 11),
        serde_json::json!({
            "signatures": [{
                "label": "foo bar {flags} <p1> <p2> (p3)",
                "parameters": [
                    {"label": "p1", "documentation": {"value": ": `<int>`"}},
                    {"label": "p2", "documentation": {"value": ": `<string>` - doc"}},
                    {"label": "p3", "documentation": {"value": ": `<int>` - (optional, default: `1`)"}},
                ],
                "activeParameter": 1
            }],
            "activeSignature": 0,
            "activeParameter": 1
        })
    )]
    #[case::custom_command_foo_baz(
        Some(r#"export def "foo bar" [
    p1: int
    p2: string, # doc
    p3?: int = 1
] {}"#),
        (10, 15),
        serde_json::json!({
            "signatures": [{
                "label": "foo baz {flags} <p1> <p2> (p3)",
                "parameters": [
                    {"label": "p1", "documentation": {"value": ": `<int>`"}},
                    {"label": "p2", "documentation": {"value": ": `<string>` - doc"}},
                    {"label": "p3", "documentation": {"value": ": `<int>` - (optional, default: `1`)"}},
                    {"label": "-h, --help", "documentation": {"value": " - Display the help message for this command"}},
                ],
                "activeParameter": 2
            }],
            "activeSignature": 0,
            "activeParameter": 2
        })
    )]
    fn signature_help_request(
        #[case] config: Option<&str>,
        #[case] cursor_position: (u32, u32),
        #[case] expected: serde_json::Value,
    ) {
        let (client_connection, _recv) = initialize_language_server(config, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/hints/signature.nu");
        let script = path_to_uri(&script);

        open_unchecked(&client_connection, script.clone());
        let (line, character) = cursor_position;
        let resp = send_signature_help_request(&client_connection, script, line, character);

        assert_json_include!(
            actual: result_from_message(resp),
            expected: expected
        );
    }
}
