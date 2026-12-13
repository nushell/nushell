use crate::{LanguageServer, span_to_range, uri_to_path};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionItemLabelDetails, CompletionList,
    CompletionParams, CompletionResponse, CompletionTextEdit, Documentation, InsertTextFormat,
    MarkupContent, MarkupKind, Range, TextEdit,
};
use nu_cli::{CompletionEngine, SemanticSuggestion, SuggestionKind, preview_path};
use nu_protocol::{
    DeclId, PositionalArg, Span, SyntaxShape, Type,
    engine::{CommandType, EngineState, Stack},
};
use nu_utils::strip_ansi_unlikely;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::Path};

const MAX_DETAIL_CHARS: usize = 80;
const PREVIEW_WIDTH: u16 = 80;
/// How many offered paths are kept for resolving: past it, those of earlier lists are forgotten.
const OFFERED_PATHS: usize = 4096;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ResolveData {
    Decl(usize),
    Path(String),
}

fn completion_stack(engine_state: &EngineState) -> Stack {
    let mut stack = Stack::new();
    stack.active_overlays = engine_state
        .active_overlay_names(&[])
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    stack
}

fn externals_capped(max_results: i64, results: &[SemanticSuggestion]) -> bool {
    usize::try_from(max_results).is_ok_and(|max| {
        max > 0
            && results
                .iter()
                .filter(|r| {
                    matches!(
                        r.detail.kind,
                        Some(SuggestionKind::Command(CommandType::External, _))
                    )
                })
                .count()
                >= max
    })
}

fn sort_text(rank: usize, total: usize) -> String {
    let width = total.to_string().len().max(4);
    format!("{rank:0width$}")
}

fn plain(text: &str) -> String {
    strip_ansi_unlikely(text).trim().to_owned()
}

fn markup(kind: MarkupKind, value: String) -> Documentation {
    Documentation::MarkupContent(MarkupContent { kind, value })
}

impl LanguageServer {
    pub(crate) fn complete(&mut self, params: &CompletionParams) -> Option<CompletionResponse> {
        let path_uri = &params.text_document_position.text_document.uri;
        let (file_text, location) = {
            let docs = self.docs.lock().ok()?;
            let file = docs.get_document(path_uri)?;
            let text = file.get_content(None).to_owned();
            let loc = text.floor_char_boundary(
                (file.offset_at(params.text_document_position.position) as usize).min(text.len()),
            );
            (text, loc)
        };
        let file_path = uri_to_path(path_uri);
        let filename = file_path.to_str()?;

        let engine_state = self.new_engine_state(Some(path_uri));
        let completer = CompletionEngine::new(&engine_state, &completion_stack(&engine_state));
        let results = completer.fetch_completions_within_file(filename, location, &file_text);
        if results.is_empty() {
            return None;
        }

        let is_incomplete = externals_capped(
            engine_state.get_config().completions.external.max_results,
            &results,
        );
        let docs = self.docs.lock().ok()?;
        let file = docs.get_document(path_uri)?;
        let (total, base_decls) = (results.len(), self.initial_engine_state.num_decls());
        let cwd = engine_state.cwd(None).ok().map(|c| c.into_std_path_buf());
        if self.offered_paths.len() > OFFERED_PATHS {
            self.offered_paths.clear();
        }
        let items: Vec<CompletionItem> = results
            .into_iter()
            .enumerate()
            .map(|(rank, r)| {
                let sp = r.suggestion.span;
                let range = span_to_range(&Span::new(sp.start, sp.end.max(sp.start)), file, 0);
                let mut item = Self::completion_item_from_suggestion(
                    &engine_state,
                    base_decls,
                    cwd.as_deref(),
                    &mut self.offered_paths,
                    r,
                    range,
                );
                item.sort_text = Some(sort_text(rank, total));
                item
            })
            .collect();
        Some(if is_incomplete {
            CompletionResponse::List(CompletionList {
                is_incomplete,
                items,
            })
        } else {
            CompletionResponse::Array(items)
        })
    }

    pub(crate) fn resolve_completion_item(
        &mut self,
        item: &CompletionItem,
    ) -> Option<CompletionItem> {
        let mut item = item.clone();
        let doc = match item
            .data
            .clone()
            .and_then(|d| serde_json::from_value::<ResolveData>(d).ok())
        {
            Some(ResolveData::Decl(id)) if id < self.initial_engine_state.num_decls() => {
                let decl = self.initial_engine_state.get_decl(DeclId::new(id));
                Some(markup(
                    MarkupKind::Markdown,
                    Self::get_decl_description(decl, item.detail.is_some()),
                ))
            }
            Some(ResolveData::Path(path)) if self.offered_paths.contains(&path) => {
                let rows = preview_path(Path::new(&path), PREVIEW_WIDTH);
                (!rows.is_empty()).then(|| {
                    let body = rows.join("\n");
                    let fence = "`".repeat(
                        (body.split(|c| c != '`').map(str::len).max().unwrap_or(0) + 1).max(3),
                    );
                    markup(MarkupKind::Markdown, format!("{fence}\n{body}\n{fence}"))
                })
            }
            _ => None,
        };
        item.documentation = doc.or(item.documentation);
        Some(item)
    }

    /// The item of `suggestion`. A file or directory it offers is added to `offered`, the paths
    /// resolving an item may preview.
    fn completion_item_from_suggestion(
        engine_state: &EngineState,
        base_decls: usize,
        cwd: Option<&Path>,
        offered: &mut HashSet<String>,
        suggestion: SemanticSuggestion,
        range: Range,
    ) -> CompletionItem {
        let (kind, chose_spacing, suggestion) = (
            suggestion.detail.kind,
            suggestion.chose_spacing,
            suggestion.suggestion,
        );
        let detail = suggestion.description.as_deref().map(plain).filter(|d| {
            !d.is_empty() && !d.contains('\n') && d.chars().count() <= MAX_DETAIL_CHARS
        });
        let doc_parts: Vec<String> = detail
            .is_none()
            .then(|| suggestion.description.as_deref().map(plain))
            .flatten()
            .into_iter()
            .chain(suggestion.extra.iter().flatten().map(|l| plain(l)))
            .filter(|p| !p.is_empty())
            .collect();
        let mut documentation =
            (!doc_parts.is_empty()).then(|| markup(MarkupKind::PlainText, doc_parts.join("\n")));
        let (mut data, mut insert_text_format, mut idx) = (None, None, 0);
        let mut snippet_text = suggestion.value.clone();
        match &kind {
            Some(SuggestionKind::Command(_, Some(decl_id)))
                if engine_state.num_decls() > decl_id.get() =>
            {
                let cmd = engine_state.get_decl(*decl_id);
                if decl_id.get() < base_decls {
                    data = serde_json::to_value(ResolveData::Decl(decl_id.get())).ok();
                } else {
                    documentation = Some(markup(
                        MarkupKind::Markdown,
                        Self::get_decl_description(cmd, detail.is_some()),
                    ));
                }
                insert_text_format = Some(InsertTextFormat::SNIPPET);
                let signature = cmd.signature();
                let mut arg_wrapper =
                    |arg: &PositionalArg, text: String, optional: bool| -> String {
                        idx += 1;
                        match &arg.shape {
                            SyntaxShape::Block | SyntaxShape::MatchBlock => {
                                format!("{{ ${{{idx}:{text}}} }}")
                            }
                            SyntaxShape::Keyword(kwd, _) => {
                                let k = String::from_utf8_lossy(kwd);
                                if optional {
                                    idx += 1;
                                    format!("${{{}:{k} ${{{idx}:{text}}}}}", idx - 1)
                                } else {
                                    format!("{k} ${{{idx}:{text}}}")
                                }
                            }
                            _ => format!("${{{idx}:{text}}}"),
                        }
                    };
                for req in signature.required_positional {
                    snippet_text.push(' ');
                    snippet_text.push_str(&arg_wrapper(&req, req.name.clone(), false));
                }
                for opt in signature.optional_positional {
                    snippet_text.push(' ');
                    snippet_text.push_str(&arg_wrapper(&opt, format!("{}?", opt.name), true));
                }
                if let Some(rest) = signature.rest_positional {
                    idx += 1;
                    use std::fmt::Write as _;
                    let _ = write!(snippet_text, " ${{{idx}:...{}}}", rest.name);
                }
            }
            Some(SuggestionKind::File | SuggestionKind::Directory) => {
                if let Some(cwd) = cwd {
                    let path = nu_path::expand_path_with(suggestion.display_value(), cwd, true);
                    let path = path.to_string_lossy().into_owned();
                    data = serde_json::to_value(ResolveData::Path(path.clone())).ok();
                    offered.insert(path);
                }
            }
            _ => {}
        }
        let spaced_here = chose_spacing
            || matches!(
                kind,
                Some(
                    SuggestionKind::Command(..)
                        | SuggestionKind::Flag
                        | SuggestionKind::Operator
                        | SuggestionKind::Module
                )
            );
        if idx == 0 && suggestion.append_whitespace && spaced_here {
            snippet_text.push(' ');
        }

        let text_edit = Some(CompletionTextEdit::Edit(TextEdit {
            range,
            new_text: snippet_text,
        }));

        CompletionItem {
            label: plain(suggestion.display_value()),
            label_details: kind.as_ref().map(|kind| CompletionItemLabelDetails {
                detail: None,
                description: Some(Self::kind_description(kind)),
            }),
            detail,
            documentation,
            kind: kind.as_ref().map(Self::lsp_completion_item_kind),
            filter_text: Some(suggestion.value),
            text_edit,
            insert_text_format,
            data,
            ..Default::default()
        }
    }

    fn kind_description(kind: &SuggestionKind) -> String {
        match kind {
            SuggestionKind::Value(t) => t.to_string(),
            SuggestionKind::Command(cmd, _) => cmd.to_string(),
            SuggestionKind::CellPath => "cell path".to_string(),
            SuggestionKind::Directory => "directory".to_string(),
            SuggestionKind::File => "file".to_string(),
            SuggestionKind::Flag => "flag".to_string(),
            SuggestionKind::Module => "module".to_string(),
            SuggestionKind::Operator => "operator".to_string(),
            SuggestionKind::Variable => "variable".to_string(),
        }
    }

    fn lsp_completion_item_kind(suggestion_kind: &SuggestionKind) -> CompletionItemKind {
        match suggestion_kind {
            SuggestionKind::Value(t) => match t {
                Type::Bool | Type::Nothing => CompletionItemKind::CONSTANT,
                Type::Filesize | Type::Duration => CompletionItemKind::UNIT,
                Type::Record(_) | Type::Table(_) => CompletionItemKind::STRUCT,
                Type::CellPath => CompletionItemKind::PROPERTY,
                _ => CompletionItemKind::VALUE,
            },
            SuggestionKind::CellPath => CompletionItemKind::PROPERTY,
            SuggestionKind::Command(c, _) => match c {
                CommandType::Keyword => CompletionItemKind::KEYWORD,
                CommandType::Builtin | CommandType::Plugin => CompletionItemKind::FUNCTION,
                CommandType::Alias => CompletionItemKind::REFERENCE,
                CommandType::External => CompletionItemKind::INTERFACE,
                CommandType::Custom => CompletionItemKind::METHOD,
            },
            SuggestionKind::Directory => CompletionItemKind::FOLDER,
            SuggestionKind::File => CompletionItemKind::FILE,
            SuggestionKind::Flag => CompletionItemKind::FIELD,
            SuggestionKind::Module => CompletionItemKind::MODULE,
            SuggestionKind::Operator => CompletionItemKind::OPERATOR,
            SuggestionKind::Variable => CompletionItemKind::VARIABLE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ResolveData, externals_capped, sort_text};
    use crate::tests::{initialize_language_server, open, open_unchecked, result_from_message};
    use crate::{LanguageServer, path_to_uri};
    use assert_json_diff::assert_json_include;
    use lsp_server::{Connection, Message};
    use lsp_types::{
        CompletionItemKind, CompletionParams, PartialResultParams, Position,
        TextDocumentIdentifier, TextDocumentPositionParams, Uri, WorkDoneProgressParams,
        request::{Completion, Request, ResolveCompletionItem},
    };
    use nu_cli::{Detail, SemanticSuggestion, SuggestionKind};
    use nu_protocol::{Type, engine::CommandType};
    use nu_test_support::prelude::*;
    use rstest::rstest;

    fn send_complete_request(
        client_connection: &Connection,
        uri: Uri,
        line: u32,
        character: u32,
    ) -> Message {
        client_connection
            .sender
            .send(Message::Request(lsp_server::Request {
                id: 2.into(),
                method: Completion::METHOD.to_string(),
                params: serde_json::to_value(CompletionParams {
                    text_document_position: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: Position { line, character },
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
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
    #[case::variable("var.nu", (2, 9), None, serde_json::json!([
        {
            "label": "$greeting",
            "labelDetails": { "description": "variable" },
            "textEdit": {
                "newText": "$greeting",
                "range": { "start": { "character": 5, "line": 2 }, "end": { "character": 9, "line": 2 } }
            },
            "kind": 6
        }
    ]))]
    #[case::local_variable("var.nu", (5, 10), None, serde_json::json!([
        {
            "label": "$bar",
            "labelDetails": { "description": "variable" },
            "textEdit": {
                "newText": "$bar",
                "range": { "start": { "character": 7, "line": 5 }, "end": { "character": 11, "line": 5 } }
            },
            "kind": 6
        }
    ]))]
    #[case::keyword("keyword.nu", (0, 2), None, serde_json::json!([
        {
            "label": "overlay",
            "labelDetails": { "description": "keyword" },
            "textEdit": {
                "newText": "overlay ",
                "range": { "start": { "character": 0, "line": 0 }, "end": { "character": 2, "line": 0 } }
            },
            "kind": 14
        }
    ]))]
    #[case::cell_path_first("cell_path.nu", (1, 5), None, serde_json::json!([
        {
            "label": "\"1\"",
            "detail": "string",
            "textEdit": {
                "newText": "\"1\"",
                "range": { "start": { "line": 1, "character": 5 }, "end": { "line": 1, "character": 9 } }
            },
            "kind": 10
        }
    ]))]
    #[case::cell_path_second("cell_path.nu", (1, 10), None, serde_json::json!([
        {
            "label": "baz",
            "detail": "int",
            "textEdit": {
                "newText": "baz",
                "range": { "start": { "line": 1, "character": 10 }, "end": { "line": 1, "character": 11 } }
            },
            "kind": 10
        }
    ]))]
    #[case::command_with_line("utf_pipeline.nu", (0, 13), None, serde_json::json!([
        {
            "label": "str trim",
            "filterText": "str trim",
            "sortText": "0000",
            "labelDetails": { "description": "built-in" },
            "detail": "Trim whitespace or specific character.",
            "textEdit": {
                "range": { "start": { "line": 0, "character": 8 }, "end": { "line": 0, "character": 13 }, },
                "newText": "str trim ${1:...rest}"
            },
            "insertTextFormat": 2,
            "kind": 3
        }
    ]))]
    #[case::external_completer(
        "external.nu", (0, 11),
        Some("$env.config.completions.external.completer = {|input| ['--background']}"),
        serde_json::json!([{
            "label": "--background",
            "labelDetails": { "description": "string" },
            "textEdit": {
                "newText": "--background",
                "range": { "start": { "line": 0, "character": 5 }, "end": { "line": 0, "character": 11 } }
            },
        }])
    )]
    #[case::fallback_beginning("fallback.nu", (0, 0), None, serde_json::json!([
        {
            "label": "alias",
            "labelDetails": { "description": "keyword" },
            "detail": "Alias a command (with optional flags) to a new name.",
            "textEdit": {
                "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 }, },
                "newText": "alias ${1:name} = ${2:initial_value}"
            },
            "insertTextFormat": 2,
            "kind": 14
        }
    ]))]
    #[case::fallback_whitespace("fallback.nu", (3, 2), None, serde_json::json!([
        {
            "label": "alias",
            "labelDetails": { "description": "keyword" },
            "detail": "Alias a command (with optional flags) to a new name.",
            "textEdit": {
                "range": { "start": { "line": 3, "character": 2 }, "end": { "line": 3, "character": 2 }, },
                "newText": "alias ${1:name} = ${2:initial_value}"
            },
            "insertTextFormat": 2,
            "kind": 14
        }
    ]))]
    // Equality is offered first, then inequality.
    #[case::operator_not_equal("fallback.nu", (7, 10), None, serde_json::json!([
        {
            "label": "==",
            "labelDetails": { "description": "operator" },
            "textEdit": {
                "newText": "== ",
                "range": { "start": { "character": 10, "line": 7 }, "end": { "character": 10, "line": 7 } }
            },
            "kind": 24
        }
    ]))]
    #[case::operator_not_has("fallback.nu", (7, 15), None, serde_json::json!([
        {
            "label": "not-has",
            "labelDetails": { "description": "operator" },
            "textEdit": {
                "newText": "not-has ",
                "range": { "start": { "character": 10, "line": 7 }, "end": { "character": 15, "line": 7 } }
            },
            "kind": 24
        }
    ]))]
    #[case::use_module("use.nu", (4, 17), None, serde_json::json!([
        {
            "label": "std-rfc",
            "labelDetails": { "description": "module" },
            "textEdit": {
                "newText": "std-rfc",
                "range": { "start": { "character": 11, "line": 4 }, "end": { "character": 17, "line": 4 } }
            },
            "kind": 9
        }
    ]))]
    #[case::use_null_device("use.nu", (6, 14), None, serde_json::json!([
        {
            "label": "null_device",
            "labelDetails": { "description": "variable" },
            "textEdit": {
                "newText": "null_device",
                "range": { "start": { "character": 8, "line": 6 }, "end": { "character": 14, "line": 6 } }
            },
            "kind": 6
        }
    ]))]
    #[case::use_foo("use.nu", (7, 13), None, serde_json::json!([
        {
            "label": "foo",
            "labelDetails": { "description": "variable" },
            "textEdit": {
                "newText": "foo",
                "range": { "start": { "character": 11, "line": 7 }, "end": { "character": 14, "line": 7 } }
            },
            "kind": 6
        }
    ]))]
    #[case::use_submodule("use.nu", (20, 4), None, serde_json::json!([
        {
            "label": "dirs",
            "labelDetails": { "description": "custom" },
            "textEdit": {
                "newText": "dirs ",
                "range": { "start": { "character": 0, "line": 20 }, "end": { "character": 4, "line": 20 } }
            },
            "kind": 2
        },
        {
            "label": "dirs next",
            "labelDetails": { "description": "custom" },
            "textEdit": {
                "newText": "dirs next ",
                "range": { "start": { "character": 0, "line": 20 }, "end": { "character": 4, "line": 20 } }
            },
            "kind": 2
        },
    ]))]
    #[case::command_prefix_ignores_untyped_argument("command.nu", (0, 6), None, serde_json::json!([
        { "label": "config", "detail": "Edit nushell configuration files.", "kind": 3 },
        {
            "label": "config nu",
            "detail": "Edit nu configurations.",
            "textEdit": { "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 6 } },
                "newText": "config nu"
            }
        }
    ]))]
    #[case::command_multiword_prefix("command.nu", (0, 8), None, serde_json::json!([
        { "label": "config n foo bar", "detail": "detail", "kind": 2 },
        {
            "label": "config nu",
            "detail": "Edit nu configurations.",
            "textEdit": { "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 8 } },
                "newText": "config nu "
            }
        }
    ]))]
    #[case::command_fallback("command.nu", (13, 9), None, serde_json::json!([
        { "label": "config n foo bar", "detail": "detail", "kind": 2 }
    ]))]
    #[case::short_flag_name("command.nu", (15, 17), None, serde_json::json!([
        {
            "label": "-e",
            "detail": "Byte encode endian, available options: native(default), little, big.",
            "textEdit": {
                "newText": "-e",
                "range": { "start": { "character": 15, "line": 15 }, "end": { "character": 17, "line": 15 } }
            },
            "kind": 5 }
    ]))]
    #[case::short_flag_value("command.nu", (15, 20), None, serde_json::json!([
        { "label": "big", "kind": 12 }
    ]))]
    #[case::long_flag_name("command.nu", (2, 22), None, serde_json::json!([
        {
            "label": "--long",
            "detail": "test flag",
            "textEdit": {
                "newText": "--long ",
                "range": { "start": { "character": 19, "line": 2 }, "end": { "character": 22, "line": 2 } }
            },
            "kind": 5 }
    ]))]
    // The shortest of the files that start with `c`.
    #[case::fallback_file_path("fallback.nu", (5, 4), None, serde_json::json!([
        {
            "label": "custom.nu",
            "labelDetails": { "description": "file" },
            "textEdit": { "range": { "start": { "line": 5, "character": 3 }, "end": { "line": 5, "character": 4 } },
                "newText": "custom.nu"
            },
            "kind": 17
        }
    ]))]
    // The cursor is inside `bar`, so the last token is the typed prefix `b`, not `baz`.
    #[case::command_wide_custom(
        "command.nu", (23, 5), None,
        serde_json::json!([{
            "label": "b",
            "labelDetails": { "description": "string" },
            "textEdit": {
                "range": { "start": { "line": 23, "character": 4 }, "end": { "line": 23, "character": 7 } },
                "newText": "b"
            },
            "kind": 12
        }])
    )]
    #[case::command_wide_external(
        "command.nu", (28, 8),
        Some("$env.config.completions.external.completer = {|input| ['text']}"),
        serde_json::json!([{
            "label": "text",
            "labelDetails": { "description": "string" },
            "textEdit": {
                "range": { "start": { "line": 28, "character": 8 }, "end": { "line": 28, "character": 8 } },
                "newText": "text"
            },
            "kind": 12
        }])
    )]
    #[case::attributable_command_with_snippet(
        "command.nu", (21, 0), None,
        serde_json::json!([{
            "label": "def",
            "labelDetails": { "description": "keyword" },
            "textEdit": {
                "range": { "start": { "line": 21, "character": 0 }, "end": { "line": 21, "character": 0 } },
                "newText": "def ${1:def_name} ${2:params} ${3:block}"
            },
            "kind": 14
        }])
    )]
    #[case::custom_completion_with_position_and_span(
        "custom.nu", (13, 15), None,
        serde_json::json!([{
            "label": "foo",
            "labelDetails": { "description": "string" },
            "textEdit": {
                "range": { "start": { "line": 13, "character": 14 }, "end": { "line": 13, "character": 16 } },
                "newText": "foo"
            },
            "kind": 12
        }])
    )]
    #[case::custom_completion_with_position_and_span_on_fallback(
        "custom.nu", (13, 17), None,
        serde_json::json!([{
            "label": "foo",
            "labelDetails": { "description": "string" },
            "textEdit": {
                "range": { "start": { "line": 13, "character": 16 }, "end": { "line": 13, "character": 17 } },
                "newText": "foo"
            },
            "kind": 12
        }])
    )]
    #[case::custom_completion_with_position_and_span_on_flag_value(
        "custom.nu", (13, 30), None,
        serde_json::json!([{
            "label": "foo",
            "labelDetails": { "description": "string" },
            "textEdit": {
                "range": { "start": { "line": 13, "character": 29 }, "end": { "line": 13, "character": 31 } },
                "newText": "foo"
            },
            "kind": 12
        }])
    )]
    fn completion_single_request(
        #[case] filename: &str,
        #[case] cursor_position: (u32, u32),
        #[case] config: Option<&str>,
        #[case] expected: serde_json::Value,
    ) {
        let (client_connection, _recv) = initialize_language_server(config, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/completion");
        script.push(filename);
        let script = path_to_uri(&script);

        open_unchecked(&client_connection, script.clone());
        let (line, character) = cursor_position;
        let resp = send_complete_request(&client_connection, script, line, character);

        assert_json_include!(
            actual: result_from_message(resp),
            expected: expected
        );
    }

    /// Sends `completionItem/resolve` for `item` and returns the resolved item.
    fn resolve(client_connection: &Connection, item: &serde_json::Value) -> serde_json::Value {
        client_connection
            .sender
            .send(Message::Request(lsp_server::Request {
                id: 3.into(),
                method: ResolveCompletionItem::METHOD.to_string(),
                params: item.clone(),
            }))
            .unwrap();
        result_from_message(
            client_connection
                .receiver
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap(),
        )
    }

    /// Completes at `cursor` in an unsaved document with `text`, located in the fixtures
    /// directory, so that the text is all the server knows about it.
    fn complete_text(config: Option<&str>, text: &str, cursor: (u32, u32)) -> serde_json::Value {
        let dir = FIXTURES.join("lsp/completion");
        let (client_connection, _recv) = initialize_language_server(config, None);
        complete_text_in(&client_connection, &dir, text, cursor)
    }

    /// Like [`complete_text`], for a document in `dir` on a server that is already running.
    fn complete_text_in(
        client_connection: &Connection,
        dir: &std::path::Path,
        text: &str,
        (line, character): (u32, u32),
    ) -> serde_json::Value {
        let uri = path_to_uri(dir.join("unsaved.nu"));
        open(client_connection, uri.clone(), Some(text.to_owned())).unwrap();
        result_from_message(send_complete_request(
            client_connection,
            uri,
            line,
            character,
        ))
    }

    /// The `label`s of the items of a completion response, in order.
    fn labels(response: &serde_json::Value) -> Vec<&str> {
        response
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["label"].as_str().unwrap())
            .collect()
    }

    fn complete_with_config(cfg: &str, text: &str, cursor: (u32, u32)) -> serde_json::Value {
        complete_text(Some(cfg), text, cursor)
    }

    #[test]
    fn unit_helpers_and_inline_completion_features() {
        assert_eq!(
            (
                sort_text(0, 3),
                sort_text(42, 100),
                sort_text(9_999, 10_000),
                sort_text(10_000, 10_001),
            ),
            ("0000".into(), "0042".into(), "09999".into(), "10000".into())
        );
        let texts: Vec<String> = (0..12_000).map(|r| sort_text(r, 12_000)).collect();
        assert!(texts.windows(2).all(|w| w[0] <= w[1]));

        for (kind, item_kind) in [
            (
                SuggestionKind::Value(Type::String),
                CompletionItemKind::VALUE,
            ),
            (
                SuggestionKind::Value(Type::Bool),
                CompletionItemKind::CONSTANT,
            ),
            (
                SuggestionKind::Value(Type::Filesize),
                CompletionItemKind::UNIT,
            ),
            (
                SuggestionKind::Value(Type::Duration),
                CompletionItemKind::UNIT,
            ),
            (
                SuggestionKind::Value(Type::Record(Default::default())),
                CompletionItemKind::STRUCT,
            ),
            (
                SuggestionKind::Value(Type::CellPath),
                CompletionItemKind::PROPERTY,
            ),
            (SuggestionKind::CellPath, CompletionItemKind::PROPERTY),
            (
                SuggestionKind::Command(CommandType::Builtin, None),
                CompletionItemKind::FUNCTION,
            ),
            (
                SuggestionKind::Command(CommandType::Custom, None),
                CompletionItemKind::METHOD,
            ),
            (
                SuggestionKind::Command(CommandType::Keyword, None),
                CompletionItemKind::KEYWORD,
            ),
            (
                SuggestionKind::Command(CommandType::External, None),
                CompletionItemKind::INTERFACE,
            ),
            (
                SuggestionKind::Command(CommandType::Alias, None),
                CompletionItemKind::REFERENCE,
            ),
            (SuggestionKind::Flag, CompletionItemKind::FIELD),
            (SuggestionKind::Variable, CompletionItemKind::VARIABLE),
            (SuggestionKind::Module, CompletionItemKind::MODULE),
            (SuggestionKind::Operator, CompletionItemKind::OPERATOR),
            (SuggestionKind::File, CompletionItemKind::FILE),
            (SuggestionKind::Directory, CompletionItemKind::FOLDER),
        ] {
            assert_eq!(LanguageServer::lsp_completion_item_kind(&kind), item_kind);
        }
        assert_eq!(
            LanguageServer::kind_description(&SuggestionKind::Value(Type::Int)),
            "int"
        );
        assert_eq!(
            LanguageServer::kind_description(&SuggestionKind::CellPath),
            "cell path"
        );

        let mk = |k| SemanticSuggestion {
            detail: Detail {
                kind: Some(k),
                ..Detail::default()
            },
            ..Default::default()
        };
        let res = vec![
            mk(SuggestionKind::Command(CommandType::External, None)),
            mk(SuggestionKind::Command(CommandType::Builtin, None)),
            mk(SuggestionKind::Command(CommandType::External, None)),
        ];
        assert!(externals_capped(2, &res) && !externals_capped(3, &res));
        assert!(!externals_capped(0, &res));
        assert_eq!(
            serde_json::to_value(ResolveData::Decl(7)).unwrap(),
            serde_json::json!({ "decl": 7 })
        );

        // Reuse one default server across completion-language (`extern`/`type`/spread) checks.
        let (client, _recv) = initialize_language_server(None, None);
        let dir = FIXTURES.join("lsp/completion");
        for (line, cursor, expected) in [
            (
                "extern other [b: string@git-refs.]",
                (1, 33),
                &["kind", "name"][..],
            ),
            (
                "extern other [b: string@git-refs.name(k)]",
                (1, 39),
                &["kind"],
            ),
            ("extern \"tool --m\" []", (1, 16), &["--mode"]),
            ("extern other [b: ssh-t]", (1, 22), &["ssh-target"]),
        ] {
            let text = format!(
                "def git-refs []: nothing -> table<name: string, kind: string> {{ [] }}\n\
                 {line}\nextern tool [--mode: string]\ntype ssh-target = [host: string]\n"
            );
            assert_eq!(
                labels(&complete_text_in(&client, &dir, &text, cursor)),
                expected
            );
        }

        let exp_ls = serde_json::json!([{
            "label": "alias",
            "textEdit": {
                "range": {
                    "start": { "line": 0, "character": 1 },
                    "end": { "line": 0, "character": 1 }
                }
            }
        }]);
        let ls_actual = complete_text_in(&client, &dir, "(ls)", (0, 1));
        assert_json_include!(actual: ls_actual, expected: exp_ls);
        let trim_flags = complete_text_in(&client, &dir, "str trim -- foo", (0, 11));
        assert!(labels(&trim_flags).contains(&"--char"));

        for (text, cursor, label, cols) in [
            (
                "def foo [bar: int] {\n  echo ($ba)\n}", // spellchecker:disable-line
                (1, 11),
                "$bar",
                (8, 11),
            ),
            ("[1 2] | each {|it| ($i) }", (0, 22), "$it", (20, 22)),
            ("let 变量 = 42\necho \"🦀\" $变", (1, 12), "$变量", (10, 12)),
            (
                "def demo [alpha: int] { $alpha + 1 }",
                (0, 27),
                "$alpha",
                (24, 30),
            ),
        ] {
            let resp = complete_text_in(&client, &dir, text, cursor);
            let found = resp
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["label"] == label)
                .expect(label);
            let range = &found["textEdit"]["range"];
            assert_eq!(
                (
                    range["start"]["character"].as_u64(),
                    range["end"]["character"].as_u64()
                ),
                (Some(cols.0), Some(cols.1))
            );
        }

        let spread_src = "# Output format options\ntype fmt-opts = [(--json | --yaml)]\n\
            extern mycmd [...fmt-opts, --verbose]\nmycmd --json --";
        let spread_resp = complete_text_in(&client, &dir, spread_src, (3, 15));
        let spread_lbls = labels(&spread_resp);
        assert!(spread_lbls.contains(&"--verbose"));
        assert!(!spread_lbls.contains(&"--yaml") && !spread_lbls.contains(&"--json"));

        let long = "x".repeat(200);
        let cfg = format!(
            "$env.config.completions.external.completer = {{|input| \
             [{{value: 'flag', description: '{long}'}}, {{value: 'other', description: 'short'}}]}}"
        );
        let long_resp = complete_with_config(&cfg, "sudo --b", (0, 8));
        assert!(long_resp[0]["detail"].is_null() && long_resp[0]["documentation"]["value"] == long);
        assert_eq!(long_resp[1]["detail"], "short");
    }

    /// A file is not completed with what another file defines: the delta of the file parsed
    /// last is kept for requests about that file only.
    #[test]
    fn a_file_is_not_completed_with_what_another_file_defines() {
        let (client, _recv) = initialize_language_server(None, None);
        let dir = FIXTURES.join("lsp/completion");
        let (defines, asks) = (
            path_to_uri(dir.join("defines.nu")),
            path_to_uri(dir.join("asks.nu")),
        );
        open(&client, asks.clone(), Some("only-in".into())).unwrap();
        // Opening a file parses it for its diagnostics, and keeps what it defines.
        open(&client, defines, Some("def only-in-defines [] {}\n".into())).unwrap();
        let response = result_from_message(send_complete_request(&client, asks, 0, 7));
        assert!(
            response
                .as_array()
                .is_none_or(|items| !items.iter().any(|i| i["label"] == "only-in-defines")),
            "{response}"
        );
    }

    #[test]
    fn lazy_item_resolution_quoted_previews_and_incomplete_externals() -> Result {
        let playground = Playground::new(
            "nu_lsp_lazy_resolution",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_CRATE_NAME"),
        )?;
        playground.file("my file.txt", "line one\nline two\n")?;
        playground.file("a dir/inner.txt", "inside")?;
        playground.file("never offered.txt", "not for the client")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for name in ["zz_one", "zz_two", "zz_three"] {
                let p = playground.empty_file(name)?;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        {
            let (client, _recv) = initialize_language_server(None, None);
            let qresp = complete_text_in(&client, playground.path(), "open my", (0, 7));
            let qitem = &qresp.as_array().unwrap()[0];
            assert_eq!(qitem["label"], "my file.txt");
            assert_eq!(
                qitem["filterText"].as_str().unwrap(),
                qitem["textEdit"]["newText"].as_str().unwrap().trim_end()
            );

            let fresp = complete_text_in(&client, playground.path(), "open a", (0, 6));
            let a_dir = format!("a dir{}", std::path::MAIN_SEPARATOR);
            let folder = fresp
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["label"] == a_dir.as_str())
                .unwrap();
            assert!(qitem["documentation"].is_null() && folder["documentation"].is_null());
            let fdoc = resolve(&client, qitem)["documentation"]["value"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(fdoc.contains("line one\nline two") && !fdoc.contains('\u{1b}'));
            let dir_doc = resolve(&client, folder);
            assert!(
                dir_doc["documentation"]["value"]
                    .as_str()
                    .unwrap()
                    .contains("inner.txt")
            );

            let comp_dir = FIXTURES.join("lsp/completion");
            let cresp = complete_text_in(&client, &comp_dir, "str trim", (0, 8));
            let citem = cresp
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["label"] == "str trim")
                .unwrap();
            assert!(citem["documentation"].is_null() && citem["data"]["decl"].is_u64());
            let cdoc = resolve(&client, citem)["documentation"]["value"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(cdoc.contains("### Usage") && cdoc.contains("### Flags"));

            // A path is previewed only if a completion offered it.
            let never_offered = playground.path().join("never offered.txt");
            for unchanged in [
                serde_json::json!({ "label": "mine", "detail": "unchanged" }),
                serde_json::json!({ "label": "mine", "data": { "decl": 99_999_999 } }),
                serde_json::json!({ "label": "mine", "data": { "path": never_offered } }),
            ] {
                assert_eq!(resolve(&client, &unchanged), unchanged);
            }

            #[cfg(unix)]
            for (max_results, incomplete) in [(2, true), (3, true), (4, false)] {
                let cfg = format!(
                    "$env.PATH = ['{}']; \
                     $env.config.completions.external.max_results = {max_results}",
                    playground.path().display()
                );
                let resp = complete_with_config(&cfg, "zz_", (0, 3));
                if incomplete {
                    let len = resp["items"].as_array().unwrap().len();
                    assert_eq!(
                        (resp["isIncomplete"].as_bool(), len),
                        (Some(true), max_results)
                    );
                } else {
                    assert_eq!(resp.as_array().unwrap().len(), 3);
                }
            }
        }
        Ok(playground.close()?)
    }
}
