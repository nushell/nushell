use crate::{
    Id, LanguageServer,
    ast::{self, find_id, find_reference_by_id, find_shorthand_bindings},
    path_to_uri, span_to_range, uri_to_file_path_or_virtual, uri_to_path,
};
use lsp_textdocument::FullTextDocument;
use lsp_types::{
    DocumentHighlight, DocumentHighlightKind, DocumentHighlightParams, Location,
    PrepareRenameResponse, ProgressToken, Range, ReferenceParams, RenameParams,
    TextDocumentPositionParams, TextEdit, Uri, WorkspaceEdit, WorkspaceFolder,
};
use miette::{IntoDiagnostic, Result, miette};
use nu_protocol::{
    Span,
    engine::{EngineState, StateWorkingSet},
};
use nu_utils::time::Instant;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::Path,
    sync::Arc,
};

/// A place where the name at the cursor occurs.
#[derive(Debug, Clone)]
pub(crate) struct Occurrence {
    pub range: Range,
    /// For a variable bound by the record shorthand `{$name}`, the field it reads. Renaming keeps
    /// it, so `{$name}` becomes `{name: $new}`.
    pub shorthand_key: Option<String>,
}

/// Message type indicating ranges of interest in each doc
#[derive(Debug)]
pub(crate) struct RangePerDoc {
    pub uri: Uri,
    pub occurrences: Vec<Occurrence>,
}

/// Message sent from background thread to main
#[derive(Debug)]
pub(crate) enum InternalMessage {
    RangeMessage(RangePerDoc),
    Cancelled(ProgressToken),
    Finished(ProgressToken),
    OnGoing(ProgressToken, u32),
}

fn find_nu_scripts_in_folder(folder_uri: &Uri) -> Result<Vec<std::path::PathBuf>> {
    let Some(path) = uri_to_path(folder_uri) else {
        return Err(miette!("\nworkspace folder does not exist."));
    };
    if !path.is_dir() {
        return Err(miette!("\nworkspace folder does not exist."));
    }

    let mut out = Vec::new();
    if nu_experimental::DC_GLOB.get() {
        let iter = nu_glob::dc_glob::glob_from(&path, "**/*.nu")
            .map_err(|err| miette!(err.to_string()))?;
        for entry in iter {
            // dc-glob returns paths relative to the folder it walked; a file URI needs the
            // absolute path the legacy backend returns.
            out.push(path.join(entry.map_err(|err| miette!(err.to_string()))?));
        }
    } else {
        let pattern = format!("{}/**/*.nu", path.to_string_lossy());
        let iter = nu_glob::glob(&pattern, nu_glob::Uninterruptible)
            .map_err(|err| miette!(err.to_string()))?;
        for entry in iter {
            out.push(entry.map_err(|err| miette!(err.to_string()))?);
        }
    }
    Ok(out)
}

/// HACK: when current file is imported (use keyword) by others in the workspace,
/// it will get parsed a second time via `parse_module_block`, so that its definitions'
/// ids are renewed, making it harder to track the references.
///
/// FIXME: cross-file shadowing can still cause false-positive/false-negative cases
///
/// This is a workaround to track the new id
struct IDTracker {
    /// ID to search, renewed on `parse_module_block`
    pub id: Id,
    /// Span of the original instance under the cursor
    pub span: Span,
    /// Name of the definition
    pub name: Box<[u8]>,
    /// Span of the original file where the request comes from
    pub file_span: Span,
    /// The redundant parsing should only happen once
    pub renewed: bool,
}

impl IDTracker {
    fn new(id: Id, span: Span, file_span: Span, working_set: &StateWorkingSet) -> Self {
        let name = match &id {
            Id::Variable(_, name) | Id::Module(_, name) => name.clone(),
            // NOTE: search by the canonical command name, some weird aliasing will be missing
            Id::Declaration(decl_id) => working_set.get_decl(*decl_id).name().as_bytes().into(),
            _ => working_set.get_span_contents(span).into(),
        };
        Self {
            id,
            span,
            name,
            file_span,
            renewed: false,
        }
    }
}

impl LanguageServer {
    /// Get initial workspace folders from initialization response
    pub(crate) fn initialize_workspace_folders(
        &mut self,
        init_params: serde_json::Value,
    ) -> Option<()> {
        if let Some(array) = init_params.get("workspaceFolders") {
            let folders: Vec<WorkspaceFolder> = serde_json::from_value(array.clone()).ok()?;
            for folder in folders {
                self.workspace_folders.insert(folder.name.clone(), folder);
            }
        }
        Some(())
    }

    /// Highlight all occurrences of the text at cursor, in current file
    pub(crate) fn document_highlight(
        &mut self,
        params: &DocumentHighlightParams,
    ) -> Option<Vec<DocumentHighlight>> {
        let path_uri = &params.text_document_position_params.text_document.uri;
        let mut engine_state = self.new_engine_state(Some(path_uri));
        let (block, file_span, working_set) =
            self.parse_file(&mut engine_state, path_uri, false)?;
        let docs = &self.docs.lock().ok()?;
        let file = docs.get_document(path_uri)?;
        let location = file.offset_at(params.text_document_position_params.position) as usize
            + file_span.start;
        let (id, cursor_span) = find_id(&block, &working_set, &location)?;
        let mut refs = find_reference_by_id(&block, &working_set, &id);
        let definition_span = Self::find_definition_span_by_id(&working_set, &id);
        if let Some(extra_span) =
            Self::reference_not_in_ast(&id, &working_set, definition_span, file_span, cursor_span)
            && !refs.iter().any(|span| span.contains_span(extra_span))
        {
            refs.push(extra_span);
        }
        Some(
            refs.iter()
                .map(|span| DocumentHighlight {
                    range: span_to_range(span, file, file_span.start),
                    kind: Some(DocumentHighlightKind::TEXT),
                })
                .collect(),
        )
    }

    /// The rename request only happens after the client received a `PrepareRenameResponse`,
    /// and a new name typed in, could happen before ranges ready for all files in the workspace folder
    pub(crate) fn rename(&mut self, params: &RenameParams) -> Option<WorkspaceEdit> {
        // changes in WorkspaceEdit have mutable key
        #[allow(clippy::mutable_key_type)]
        let changes: HashMap<Uri, Vec<TextEdit>> = self
            .occurrences
            .iter()
            .map(|(uri, occurrences)| {
                (
                    uri.clone(),
                    occurrences
                        .iter()
                        .map(|occurrence| match &occurrence.shorthand_key {
                            None => TextEdit {
                                range: occurrence.range,
                                new_text: params.new_name.to_owned(),
                            },
                            // Replace the `$` before the name too: `$name` becomes
                            // `name: $new`, so the pattern still reads the field `name`.
                            Some(key) => {
                                let mut range = occurrence.range;
                                range.start.character = range.start.character.saturating_sub(1);
                                TextEdit {
                                    range,
                                    new_text: format!("{key}: ${}", params.new_name),
                                }
                            }
                        })
                        .collect(),
                )
            })
            .collect();
        Some(WorkspaceEdit {
            changes: Some(changes),
            ..Default::default()
        })
    }

    /// Goto references response
    /// # Arguments
    /// - `timeout`: timeout in milliseconds, when timeout
    ///    1. Respond with all ranges found so far
    ///    2. Cancel the background thread
    pub(crate) fn references(
        &mut self,
        params: &ReferenceParams,
        timeout: u128,
    ) -> Option<Vec<Location>> {
        self.occurrences = BTreeMap::new();
        // start with a clean engine state
        self.need_parse = true;
        let path_uri = &params.text_document_position.text_document.uri;
        let mut engine_state = self.new_engine_state(Some(path_uri));

        let (mut working_set, id, span, file_span) = self
            .parse_and_find(
                &mut engine_state,
                path_uri,
                params.text_document_position.position,
            )
            .ok()?;

        let mut id_tracker = IDTracker::new(id.clone(), span, file_span, &working_set);
        let Some(workspace_uri) = self
            .get_workspace_folder_by_uri(path_uri)
            .map(|folder| folder.uri.clone())
        else {
            let definition_span = Self::find_definition_span_by_id(&working_set, &id);
            return Some(
                Self::find_reference_in_file(
                    &mut working_set,
                    self.docs.lock().ok()?.get_document(path_uri)?,
                    uri_to_file_path_or_virtual(path_uri).as_path(),
                    &mut id_tracker,
                    definition_span,
                )
                .into_iter()
                .map(|occurrence| Location {
                    uri: path_uri.clone(),
                    range: occurrence.range,
                })
                .collect(),
            );
        };

        let token = params
            .work_done_progress_params
            .work_done_token
            .clone()
            .unwrap_or(ProgressToken::Number(1));

        // make sure the parsing result of current file is merged in the state
        let engine_state = self.new_engine_state(Some(path_uri));
        self.channels = self
            .find_reference_in_workspace(
                engine_state,
                workspace_uri,
                token.clone(),
                "Finding references ...".to_string(),
                id_tracker,
            )
            .ok();
        // TODO: WorkDoneProgress -> PartialResults for quicker response
        // currently not enabled by `lsp_types` but hackable in `server_capabilities` json
        let time_start = Instant::now();
        loop {
            if self.handle_internal_messages().ok()? {
                break;
            }
            if time_start.elapsed().as_millis() > timeout {
                self.send_progress_end(token, Some("Timeout".to_string()))
                    .ok()?;
                self.cancel_background_thread();
                self.channels = None;
                break;
            }
        }
        Some(
            self.occurrences
                .iter()
                .flat_map(|(uri, occurrences)| {
                    occurrences.iter().map(|occurrence| Location {
                        uri: uri.clone(),
                        range: occurrence.range,
                    })
                })
                .collect(),
        )
    }

    /// 1. Parse current file to find the content at the cursor that is suitable for a workspace wide renaming
    /// 2. Parse all nu scripts in the same workspace folder, with the variable/command name in it.
    /// 3. Store the results in `self.occurrences` for later rename quest
    pub(crate) fn prepare_rename(&mut self, request: lsp_server::Request) -> Result<()> {
        let params: TextDocumentPositionParams =
            serde_json::from_value(request.params).into_diagnostic()?;
        self.occurrences = BTreeMap::new();
        // start with a clean engine state
        self.need_parse = true;

        let path_uri = &params.text_document.uri;
        let mut engine_state = self.new_engine_state(Some(path_uri));

        let (mut working_set, id, span, file_span) =
            self.parse_and_find_at(&mut engine_state, path_uri, params.position, true)?;

        if let Id::Value(_) = id {
            return Err(miette!("\nRename only works for variable/command."));
        }
        if Self::find_definition_span_by_id(&working_set, &id).is_none() {
            return Err(miette!(
                "\nDefinition not found.\nNot allowed to rename built-ins."
            ));
        }

        let docs = match self.docs.lock() {
            Ok(it) => it,
            Err(err) => return Err(miette!(err.to_string())),
        };
        let file = docs
            .get_document(path_uri)
            .ok_or_else(|| miette!("\nFailed to get document"))?;
        let range = span_to_range(&span, file, file_span.start);
        let response = PrepareRenameResponse::Range(range);
        self.connection
            .sender
            .send(lsp_server::Message::Response(lsp_server::Response {
                id: request.id,
                response_result: serde_json::to_value(response).map_err(|e| {
                    lsp_server::ResponseError {
                        code: 0,
                        message: e.to_string(),
                        data: None,
                    }
                }),
            }))
            .into_diagnostic()?;

        let mut id_tracker = IDTracker::new(id.clone(), span, file_span, &working_set);
        let Some(workspace_uri) = self
            .get_workspace_folder_by_uri(path_uri)
            .map(|folder| folder.uri.clone())
        else {
            let definition_span = Self::find_definition_span_by_id(&working_set, &id);
            self.occurrences.insert(
                path_uri.clone(),
                Self::find_reference_in_file(
                    &mut working_set,
                    file,
                    uri_to_file_path_or_virtual(path_uri).as_path(),
                    &mut id_tracker,
                    definition_span,
                ),
            );
            return Ok(());
        };
        // now continue parsing on other files in the workspace
        // make sure the parsing result of current file is merged in the state
        let engine_state = self.new_engine_state(Some(path_uri));
        self.channels = self
            .find_reference_in_workspace(
                engine_state,
                workspace_uri,
                ProgressToken::Number(0),
                "Preparing rename ...".to_string(),
                id_tracker,
            )
            .ok();
        Ok(())
    }

    fn find_reference_in_file(
        working_set: &mut StateWorkingSet,
        file: &FullTextDocument,
        fp: &Path,
        id_tracker: &mut IDTracker,
        definition_span: Option<Span>,
    ) -> Vec<Occurrence> {
        let block = nu_parser::parse(
            working_set,
            fp.to_str(),
            file.get_content(None).as_bytes(),
            false,
        );
        // NOTE: Renew the id if there's a module with the same span as the original file.
        // This requires that the initial parsing results get merged in the engine_state.
        // Pay attention to the `self.need_parse = true` and `merge_delta` assignments
        // in function `prepare_rename`/`references`
        if (!id_tracker.renewed)
            && working_set
                .find_module_by_span(id_tracker.file_span)
                .is_some()
        {
            if let Some(new_block) = working_set.find_block_by_span(id_tracker.file_span)
                && let Some((new_id, _)) =
                    ast::find_id(&new_block, working_set, &id_tracker.span.start)
            {
                id_tracker.id = new_id;
            }
            id_tracker.renewed = true;
        }
        let mut refs: Vec<Span> = find_reference_by_id(&block, working_set, &id_tracker.id);
        let shorthands = find_shorthand_bindings(&block, working_set, &id_tracker.id);

        let file_span = working_set
            .get_span_for_filename(fp.to_string_lossy().as_ref())
            .unwrap_or(Span::unknown());
        if let Some(extra_span) = Self::reference_not_in_ast(
            &id_tracker.id,
            working_set,
            definition_span,
            file_span,
            id_tracker.span,
        ) && !refs.iter().any(|span| span.contains_span(extra_span))
        {
            refs.push(extra_span)
        }

        // add_block to avoid repeated parsing
        working_set.add_block(block);
        refs.iter()
            .map(|span| Occurrence {
                range: span_to_range(span, file, file_span.start),
                shorthand_key: shorthands
                    .iter()
                    .find(|(shorthand, _)| shorthand == span)
                    .map(|(_, key)| key.clone()),
            })
            .collect()
    }

    /// NOTE: for arguments whose declaration is in a signature
    /// which is not covered in the AST
    fn reference_not_in_ast(
        id: &Id,
        working_set: &StateWorkingSet,
        definition_span: Option<Span>,
        file_span: Span,
        sample_span: Span,
    ) -> Option<Span> {
        if let (Id::Variable(_, name_ref), Some(decl_span)) = (&id, definition_span)
            && file_span.contains_span(decl_span)
            && decl_span.end > decl_span.start
        {
            let content = working_set.get_span_contents(decl_span);
            let leading = content
                .iter()
                // remove the `--` of a flag, the `...` of a rest parameter or the `$`
                // of a dollar-prefixed parameter name
                .take_while(|c| matches!(**c, b'-' | b'.' | b'$'))
                .count();
            let start = decl_span.start + leading;
            return content.get(leading..).and_then(|name| {
                name.starts_with(name_ref).then_some(Span {
                    start,
                    end: start + sample_span.end - sample_span.start,
                })
            });
        }
        None
    }

    /// Time consuming task running in a background thread
    /// communicating with the main thread using `InternalMessage`
    fn find_reference_in_workspace(
        &self,
        engine_state: EngineState,
        workspace_uri: Uri,
        token: ProgressToken,
        message: String,
        mut id_tracker: IDTracker,
    ) -> Result<(
        crossbeam_channel::Sender<bool>,
        Arc<crossbeam_channel::Receiver<InternalMessage>>,
    )> {
        let (data_sender, data_receiver) = crossbeam_channel::unbounded::<InternalMessage>();
        let (cancel_sender, cancel_receiver) = crossbeam_channel::bounded::<bool>(1);
        let engine_state = Arc::new(engine_state);
        let text_documents = self.docs.clone();
        self.send_progress_begin(token.clone(), message)?;

        std::thread::spawn(move || -> Result<()> {
            let mut working_set = StateWorkingSet::for_editing(&engine_state);
            let mut scripts: HashSet<_> = match find_nu_scripts_in_folder(&workspace_uri) {
                Ok(it) => it,
                Err(_) => {
                    data_sender
                        .send(InternalMessage::Cancelled(token.clone()))
                        .ok();
                    return Ok(());
                }
            }
            .into_iter()
            .collect();

            // For unsaved new files
            let mut opened_scripts = HashSet::new();
            let docs = match text_documents.lock() {
                Ok(it) => it,
                Err(err) => return Err(miette!(err.to_string())),
            };
            for uri in docs.documents().keys() {
                if let Some(fp) = uri_to_path(uri) {
                    opened_scripts.insert(fp.clone());
                    scripts.insert(fp);
                }
            }
            drop(docs);

            let len = scripts.len();
            let definition_span = Self::find_definition_span_by_id(&working_set, &id_tracker.id);
            let bytes_to_search = id_tracker.name.to_owned();
            let finder = memchr::memmem::Finder::new(&bytes_to_search);

            for (i, fp) in scripts.iter().enumerate() {
                #[cfg(test)]
                std::thread::sleep(std::time::Duration::from_millis(200));
                // cancel the loop on cancellation message from main thread
                if cancel_receiver.try_recv().is_ok() {
                    data_sender
                        .send(InternalMessage::Cancelled(token.clone()))
                        .into_diagnostic()?;
                    return Ok(());
                }
                let percentage = (i * 100 / len) as u32;
                let uri = path_to_uri(fp);
                let file = if opened_scripts.contains(fp) {
                    let docs = match text_documents.lock() {
                        Ok(it) => it,
                        Err(err) => return Err(miette!(err.to_string())),
                    };
                    let Some(file) = docs.get_document(&uri) else {
                        continue;
                    };
                    let doc_copy =
                        FullTextDocument::new("nu".to_string(), 0, file.get_content(None).into());
                    drop(docs);
                    doc_copy
                } else {
                    let file_bytes = match fs::read(fp) {
                        Ok(it) => it,
                        Err(_) => {
                            // continue on fs error
                            continue;
                        }
                    };
                    // skip if the file does not contain what we're looking for
                    if finder.find(&file_bytes).is_none() {
                        // progress without any data
                        data_sender
                            .send(InternalMessage::OnGoing(token.clone(), percentage))
                            .into_diagnostic()?;
                        continue;
                    }
                    FullTextDocument::new(
                        "nu".to_string(),
                        0,
                        String::from_utf8_lossy(&file_bytes).into(),
                    )
                };
                let occurrences = Self::find_reference_in_file(
                    &mut working_set,
                    &file,
                    fp,
                    &mut id_tracker,
                    definition_span,
                );
                data_sender
                    .send(InternalMessage::RangeMessage(RangePerDoc {
                        uri,
                        occurrences,
                    }))
                    .ok();
                data_sender
                    .send(InternalMessage::OnGoing(token.clone(), percentage))
                    .ok();
            }
            data_sender
                .send(InternalMessage::Finished(token))
                .into_diagnostic()
        });
        Ok((cancel_sender, Arc::new(data_receiver)))
    }

    /// Finds the outermost file-backed workspace folder for workspace-wide searches.
    fn get_workspace_folder_by_uri(&self, uri: &Uri) -> Option<&WorkspaceFolder> {
        let uri_string = uri.to_string();
        self.workspace_folders
            .values()
            .filter(|folder| {
                let folder_uri = folder.uri.to_string();
                let folder_uri = folder_uri.trim_end_matches('/');
                let Some(rest) = uri_string.strip_prefix(folder_uri) else {
                    return false;
                };
                (rest.is_empty() || rest.starts_with('/')) && uri_to_path(&folder.uri).is_some()
            })
            .min_by_key(|folder| folder.uri.to_string().len())
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::{initialize_language_server, open, open_unchecked, send_hover_request};
    use crate::{LanguageServer, path_to_uri};
    use assert_json_diff::assert_json_eq;
    use lsp_server::{Connection, Message};
    use lsp_types::notification::{LogMessage, Notification, Progress};
    use lsp_types::{
        DocumentHighlightParams, InitializeParams, PartialResultParams, Position, ReferenceContext,
        ReferenceParams, RenameParams, TextDocumentIdentifier, TextDocumentPositionParams, Uri,
        WorkDoneProgressParams, WorkspaceFolder, request, request::Request,
    };
    use nu_protocol::engine::EngineState;
    use nu_test_support::prelude::*;
    use rstest::rstest;
    use std::str::FromStr;

    // Helper functions to reduce JSON duplication
    fn make_range(
        start_line: u32,
        start_char: u32,
        end_line: u32,
        end_char: u32,
    ) -> serde_json::Value {
        serde_json::json!({
            "start": { "line": start_line, "character": start_char },
            "end": { "line": end_line, "character": end_char }
        })
    }

    fn make_location_ref(
        uri_suffix: &str,
        start_line: u32,
        start_char: u32,
        end_line: u32,
        end_char: u32,
    ) -> serde_json::Value {
        serde_json::json!({
            "uri": uri_suffix,
            "range": make_range(start_line, start_char, end_line, end_char)
        })
    }

    fn make_text_edit(
        start_line: u32,
        start_char: u32,
        end_line: u32,
        end_char: u32,
    ) -> serde_json::Value {
        serde_json::json!({
            "range": make_range(start_line, start_char, end_line, end_char),
            "newText": "new"
        })
    }

    fn make_highlight(
        start_line: u32,
        start_char: u32,
        end_line: u32,
        end_char: u32,
    ) -> serde_json::Value {
        serde_json::json!({
            "range": make_range(start_line, start_char, end_line, end_char),
            "kind": 1
        })
    }

    fn send_reference_request(
        client_connection: &Connection,
        uri: Uri,
        line: u32,
        character: u32,
        num: usize,
    ) -> Vec<Message> {
        client_connection
            .sender
            .send(Message::Request(lsp_server::Request {
                id: 1.into(),
                method: request::References::METHOD.to_string(),
                params: serde_json::to_value(ReferenceParams {
                    text_document_position: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: Position { line, character },
                    },
                    context: ReferenceContext {
                        include_declaration: true,
                    },
                    partial_result_params: PartialResultParams::default(),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                })
                .unwrap(),
            }))
            .unwrap();

        (0..num)
            .map(|_| {
                client_connection
                    .receiver
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
            })
            .collect()
    }

    fn send_rename_prepare_request(
        client_connection: &Connection,
        uri: Uri,
        line: u32,
        character: u32,
        num: usize,
        immediate_cancellation: bool,
    ) -> Vec<Message> {
        client_connection
            .sender
            .send(Message::Request(lsp_server::Request {
                id: 1.into(),
                method: request::PrepareRenameRequest::METHOD.to_string(),
                params: serde_json::to_value(TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position { line, character },
                })
                .unwrap(),
            }))
            .unwrap();

        // use a hover request to interrupt
        if immediate_cancellation {
            send_hover_request(client_connection, uri, line, character);
        }

        (0..num)
            .map(|_| {
                client_connection
                    .receiver
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
            })
            .collect()
    }

    fn send_rename_request(
        client_connection: &Connection,
        uri: Uri,
        line: u32,
        character: u32,
    ) -> Message {
        client_connection
            .sender
            .send(Message::Request(lsp_server::Request {
                id: 1.into(),
                method: request::Rename::METHOD.to_string(),
                params: serde_json::to_value(RenameParams {
                    text_document_position: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: Position { line, character },
                    },
                    new_name: "new".to_string(),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                })
                .unwrap(),
            }))
            .unwrap();

        client_connection
            .receiver
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
    }

    fn send_document_highlight_request(
        client_connection: &Connection,
        uri: Uri,
        line: u32,
        character: u32,
    ) -> Message {
        client_connection
            .sender
            .send(Message::Request(lsp_server::Request {
                id: 1.into(),
                method: request::DocumentHighlightRequest::METHOD.to_string(),
                params: serde_json::to_value(DocumentHighlightParams {
                    text_document_position_params: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: Position { line, character },
                    },
                    partial_result_params: PartialResultParams::default(),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                })
                .unwrap(),
            }))
            .unwrap();

        client_connection
            .receiver
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
    }

    #[test]
    fn workspace_folder_uri_prefix_is_not_a_parent() {
        let (_client_connection, server_connection) = Connection::memory();
        let mut server =
            LanguageServer::initialize_connection(server_connection, None, EngineState::new())
                .unwrap();

        let mut folder_path = FIXTURES.clone();
        folder_path.push("lsp/work");
        server.workspace_folders.insert(
            "a".to_string(),
            WorkspaceFolder {
                name: "a".to_string(),
                uri: path_to_uri(&folder_path),
            },
        );

        let mut document_path = FIXTURES.clone();
        document_path.push("lsp/workspace/foo.nu");
        let document_uri = path_to_uri(&document_path);
        assert!(server.get_workspace_folder_by_uri(&document_uri).is_none());

        let mut inner_path = FIXTURES.clone();
        inner_path.push("lsp/workspace");
        server.workspace_folders.insert(
            "a_inner".to_string(),
            WorkspaceFolder {
                name: "a_inner".to_string(),
                uri: path_to_uri(&inner_path),
            },
        );

        let mut outer_path = FIXTURES.clone();
        outer_path.push("lsp");
        let outer_folder = WorkspaceFolder {
            name: "z_outer".to_string(),
            uri: path_to_uri(&outer_path),
        };
        server
            .workspace_folders
            .insert("z_outer".to_string(), outer_folder.clone());

        assert_eq!(
            server.get_workspace_folder_by_uri(&document_uri),
            Some(&outer_folder)
        );
    }

    #[test]
    fn references_and_rename_in_virtual_workspace() {
        let folder = Uri::from_str("vscode-vfs://github/org/repo").unwrap();
        let uri = Uri::from_str("vscode-vfs://github/org/repo/script.nu").unwrap();
        let (client_connection, _recv) = initialize_language_server(
            None,
            Some(serde_json::json!({
                "workspaceFolders": [{ "uri": folder, "name": "repo" }]
            })),
        );
        open(
            &client_connection,
            uri.clone(),
            Some("def foo [] {}\nfoo\nfoo".into()),
        )
        .unwrap();

        let refs = send_reference_request(&client_connection, uri.clone(), 1, 1, 1);
        let Message::Response(response) = &refs[0] else {
            panic!("expected a single-document references response");
        };
        let locations = response
            .response_result
            .as_ref()
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(locations.len(), 3);
        for expected in [
            make_location_ref(uri.as_str(), 0, 4, 0, 7),
            make_location_ref(uri.as_str(), 1, 0, 1, 3),
            make_location_ref(uri.as_str(), 2, 0, 2, 3),
        ] {
            assert!(locations.contains(&expected));
        }

        let prepare = send_rename_prepare_request(&client_connection, uri.clone(), 1, 1, 1, false);
        let Message::Response(response) = &prepare[0] else {
            panic!("expected a prepareRename response");
        };
        assert_json_eq!(
            response.response_result.as_ref().unwrap(),
            &make_range(1, 0, 1, 3)
        );
        let Message::Response(response) =
            send_rename_request(&client_connection, uri.clone(), 1, 1)
        else {
            panic!("expected a single-document rename response");
        };
        let result = response.response_result.unwrap();
        let edits = result["changes"][uri.as_str()].as_array().unwrap();
        assert_eq!(edits.len(), 3);
        for expected in [
            make_text_edit(0, 4, 0, 7),
            make_text_edit(1, 0, 1, 3),
            make_text_edit(2, 0, 2, 3),
        ] {
            assert!(edits.contains(&expected));
        }
    }

    /// Should not exit on malformed init_params
    #[test]
    fn malformed_init_params() {
        let (client_connection, _recv) = initialize_language_server(
            None,
            Some(serde_json::json!({ "workspaceFolders": serde_json::Value::Null })),
        );
        let mut script = FIXTURES.clone();
        script.push("lsp/workspace/foo.nu");
        let script = path_to_uri(&script);

        let notification = open_unchecked(&client_connection, script.clone());
        assert_json_eq!(
            notification,
            serde_json::json!({
                "method": "textDocument/publishDiagnostics",
                "params": {
                    "uri": script,
                    "diagnostics": []
                }
            })
        );
    }

    #[rstest]
    #[case::command_reference(
        "foo.nu", (0, 12), true,
        vec![make_location_ref("bar", 4, 2, 4, 7), make_location_ref("foo", 0, 11, 0, 16)],
    )]
    #[case::single_file_without_workspace_folder_param(
        "foo.nu", (0, 12), false,
        vec![make_location_ref("foo", 0, 11, 0, 16)],
    )]
    #[case::new_file(
        "no_such_file.nu", (0, 5), true,
        vec![make_location_ref("no_such_file", 0, 4, 0, 7)],
    )]
    #[case::new_file_without_workspace_folder_param(
        "no_such_file.nu", (0, 5), false,
        vec![make_location_ref("no_such_file", 0, 4, 0, 7)],
    )]
    #[case::quoted_command_reference(
        "bar.nu", (0, 23), true,
        vec![make_location_ref("bar", 5, 4, 5, 11), make_location_ref("foo", 6, 13, 6, 20)],
    )]
    #[case::module_path_reference(
        "baz.nu", (0, 12), true,
        vec![make_location_ref("bar", 0, 4, 0, 12), make_location_ref("baz", 6, 4, 6, 12)],
    )]
    fn reference_in_workspace(
        #[case] main_file: &str,
        #[case] cursor_position: (u32, u32),
        #[case] with_workspace_folder: bool,
        #[case] expected_refs: Vec<serde_json::Value>,
    ) {
        let mut script = FIXTURES.clone();
        script.push("lsp/workspace");
        let (client_connection, _recv) = initialize_language_server(
            None,
            serde_json::to_value(InitializeParams {
                workspace_folders: with_workspace_folder.then_some(vec![WorkspaceFolder {
                    uri: path_to_uri(&script),
                    name: "random name".to_string(),
                }]),
                ..Default::default()
            })
            .ok(),
        );
        script.push(main_file);
        let file_exists = script.is_file();
        let script = path_to_uri(&script);

        if file_exists {
            open_unchecked(&client_connection, script.clone());
        } else {
            let _ = open(
                &client_connection,
                script.clone(),
                Some("def foo [] {}".into()),
            );
        }

        let message_num = if with_workspace_folder {
            if file_exists { 6 } else { 7 }
        } else {
            1
        };
        let (line, character) = cursor_position;
        let messages = send_reference_request(
            &client_connection,
            script.clone(),
            line,
            character,
            message_num,
        );
        assert_eq!(messages.len(), message_num);
        let mut has_response = false;
        for message in messages {
            match message {
                Message::Notification(n) => assert_eq!(n.method, Progress::METHOD),
                Message::Response(r) => {
                    has_response = true;
                    let result = r.response_result.unwrap();
                    let array = result.as_array().unwrap();

                    for expected_ref in &expected_refs {
                        let mut expected = expected_ref.clone();
                        let uri_placeholder = expected["uri"].as_str().unwrap();
                        let actual_uri = if uri_placeholder
                            == main_file.strip_suffix(".nu").unwrap()
                        {
                            script.to_string()
                        } else {
                            script
                                .to_string()
                                .replace(main_file.strip_suffix(".nu").unwrap(), uri_placeholder)
                        };
                        expected["uri"] = serde_json::json!(actual_uri);
                        assert!(array.contains(&expected));
                    }
                }
                _ => panic!("unexpected message type"),
            }
        }
        assert!(has_response);
    }

    #[rstest]
    // https://github.com/nushell/nushell/issues/19733
    #[case::required(
        "def get_distance [waypoints: list<string>] { $waypoints }",
        20,
        make_range(0, 18, 0, 27),
        vec![make_text_edit(0, 18, 0, 27), make_text_edit(0, 46, 0, 55)]
    )]
    #[case::optional(
        "def get_distance [waypoints?: list<string>] { $waypoints }",
        20,
        make_range(0, 18, 0, 27),
        vec![make_text_edit(0, 18, 0, 27), make_text_edit(0, 47, 0, 56)]
    )]
    #[case::rest(
        "def get_distance [...waypoints: list<string>] { $waypoints }",
        25,
        make_range(0, 21, 0, 30),
        vec![make_text_edit(0, 21, 0, 30), make_text_edit(0, 49, 0, 58)]
    )]
    #[case::dollar(
        "def get_distance [$waypoints: list<string>] { $waypoints }",
        20,
        make_range(0, 19, 0, 28),
        vec![make_text_edit(0, 19, 0, 28), make_text_edit(0, 47, 0, 56)]
    )]
    #[case::optional_dollar(
        "def get_distance [$waypoints?: list<string>] { $waypoints }",
        20,
        make_range(0, 19, 0, 28),
        vec![make_text_edit(0, 19, 0, 28), make_text_edit(0, 48, 0, 57)]
    )]
    #[case::rest_dollar(
        "def get_distance [...$waypoints: list<string>] { $waypoints }",
        23,
        make_range(0, 22, 0, 31),
        vec![make_text_edit(0, 22, 0, 31), make_text_edit(0, 50, 0, 59)]
    )]
    fn rename_a_parameter_from_its_declaration(
        #[case] file_content: &str,
        #[case] character: u32,
        #[case] expected_prepare: serde_json::Value,
        #[case] expected_changes: Vec<serde_json::Value>,
    ) {
        let (client_connection, _recv) = initialize_language_server(None, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/rename_param.nu");
        let script = path_to_uri(&script);

        let _ = open(
            &client_connection,
            script.clone(),
            Some(file_content.into()),
        );

        // The cursor sits on the declaration of `waypoints` inside the signature.
        let messages =
            send_rename_prepare_request(&client_connection, script.clone(), 0, character, 1, false);
        let response = messages
            .into_iter()
            .find_map(|message| match message {
                Message::Response(response) => Some(response),
                _ => None,
            })
            .expect("no response to prepareRename");

        let value = match response.response_result {
            Ok(value) => value,
            Err(error) => panic!("prepareRename refused the parameter declaration: {error:?}"),
        };
        assert_json_eq!(value, expected_prepare);

        let Message::Response(r) =
            send_rename_request(&client_connection, script.clone(), 0, character)
        else {
            panic!("unexpected message type");
        };
        // The edits are reported in the order the references were collected, which says nothing
        // about the script, so compare them by position.
        let mut changes = r.response_result.unwrap()["changes"][script.to_string()]
            .as_array()
            .expect("no edits for the rename")
            .clone();
        changes.sort_by_key(|edit| {
            let start = &edit["range"]["start"];
            (start["line"].as_u64(), start["character"].as_u64())
        });
        assert_json_eq!(changes, serde_json::Value::Array(expected_changes));
    }

    #[rstest]
    #[case::quoted_command(
        "foo.nu", (6, 12), (6, 11),
        make_range(6, 13, 6, 20),
        vec![
            ("foo", vec![make_text_edit(6, 13, 6, 20)]),
            ("bar", vec![make_text_edit(5, 4, 5, 11), make_text_edit(0, 22, 0, 29)])
        ]
    )]
    #[case::module_command(
        "baz.nu", (1, 47), (6, 11),
        make_range(1, 41, 1, 56),
        vec![
            ("foo", vec![make_text_edit(10, 16, 10, 29)]),
            ("baz", vec![make_text_edit(1, 41, 1, 56), make_text_edit(2, 0, 2, 5), make_text_edit(9, 20, 9, 33)])
        ]
    )]
    #[case::command_argument(
        "foo.nu", (3, 5), (3, 5),
        make_range(3, 3, 3, 8),
        vec![("foo", vec![make_text_edit(3, 3, 3, 8), make_text_edit(1, 4, 1, 9)])]
    )]
    fn rename_operations(
        #[case] main_file: &str,
        #[case] prepare_position: (u32, u32),
        #[case] rename_position: (u32, u32),
        #[case] expected_prepare: serde_json::Value,
        #[case] expected_changes: Vec<(&str, Vec<serde_json::Value>)>,
    ) {
        let mut script = FIXTURES.clone();
        script.push("lsp/workspace");
        let (client_connection, _recv) = initialize_language_server(
            None,
            serde_json::to_value(InitializeParams {
                workspace_folders: Some(vec![WorkspaceFolder {
                    uri: path_to_uri(&script),
                    name: "random name".to_string(),
                }]),
                ..Default::default()
            })
            .ok(),
        );
        script.push(main_file);
        let script = path_to_uri(&script);

        open_unchecked(&client_connection, script.clone());

        let message_num = 6;
        let (prep_line, prep_char) = prepare_position;
        let messages = send_rename_prepare_request(
            &client_connection,
            script.clone(),
            prep_line,
            prep_char,
            message_num,
            false,
        );
        assert_eq!(messages.len(), message_num);
        let mut has_response = false;
        for message in messages {
            match message {
                Message::Notification(n) => assert_eq!(n.method, Progress::METHOD),
                Message::Response(r) => {
                    has_response = true;
                    assert_json_eq!(r.response_result.unwrap(), expected_prepare)
                }
                _ => panic!("unexpected message type"),
            }
        }
        assert!(has_response);

        let (rename_line, rename_char) = rename_position;
        if let Message::Response(r) =
            send_rename_request(&client_connection, script.clone(), rename_line, rename_char)
        {
            let changes = r.response_result.unwrap()["changes"].clone();

            for (file_suffix, expected_file_changes) in expected_changes {
                let file_uri = if file_suffix == main_file.strip_suffix(".nu").unwrap() {
                    script.to_string()
                } else {
                    script
                        .to_string()
                        .replace(main_file.strip_suffix(".nu").unwrap(), file_suffix)
                };

                let actual_changes = changes[file_uri.clone()].as_array().unwrap();
                for expected_change in expected_file_changes {
                    assert!(
                        actual_changes.contains(&expected_change),
                        "Expected change {expected_change:?} not found in actual changes for file {file_uri}",
                    );
                }
            }
        } else {
            panic!()
        }
    }

    #[test]
    fn rename_cancelled() {
        let mut script = FIXTURES.clone();
        script.push("lsp/workspace");
        let (client_connection, _recv) = initialize_language_server(
            None,
            serde_json::to_value(InitializeParams {
                workspace_folders: Some(vec![WorkspaceFolder {
                    uri: path_to_uri(&script),
                    name: "random name".to_string(),
                }]),
                ..Default::default()
            })
            .ok(),
        );
        script.push("foo.nu");
        let script = path_to_uri(&script);

        open_unchecked(&client_connection, script.clone());

        let message_num = 4;
        let messages = send_rename_prepare_request(
            &client_connection,
            script.clone(),
            6,
            12,
            message_num,
            true,
        );
        assert_eq!(messages.len(), message_num);
        if let Some(Message::Notification(cancel_notification)) = &messages.last() {
            assert_json_eq!(
                cancel_notification.params["value"],
                serde_json::json!({ "kind": "end", "message": "interrupted." })
            );
        } else {
            panic!("Progress not cancelled");
        };
        let mut has_response = false;
        for message in messages {
            match message {
                Message::Notification(n) => {
                    if n.method == LogMessage::METHOD {
                        assert_json_eq!(n.params["message"], "Workspace-wide search took too long!")
                    } else {
                        assert_eq!(n.method, Progress::METHOD)
                    };
                }
                // the response of the preempting hover request
                Message::Response(r) => {
                    has_response = true;
                    assert_json_eq!(
                        r.response_result.unwrap(),
                        serde_json::json!({
                                "contents": {
                                "kind": "markdown",
                                "value": "\n\n---\n### Usage \n```nu\n  foo str {flags}\n```\n\n### Flags\n\n  `-h`, `--help` - Display the help message for this command\n\n"
                            }
                        }),
                    )
                }
                _ => panic!("unexpected message type"),
            }
        }
        assert!(has_response);

        if let Message::Response(r) = send_rename_request(&client_connection, script, 6, 11) {
            // should not return any changes
            assert_json_eq!(r.response_result.unwrap()["changes"], serde_json::json!({}));
        } else {
            panic!()
        }
    }

    #[test]
    fn existence_of_module_block() {
        let mut script_path = FIXTURES.clone();
        script_path.push("lsp");
        script_path.push("workspace");
        let mut engine_state = nu_cmd_lang::create_default_context();
        engine_state.add_env_var(
            "PWD".into(),
            nu_protocol::Value::test_string(script_path.to_str().unwrap()),
        );
        script_path.push("bar.nu");
        let mut working_set = nu_protocol::engine::StateWorkingSet::new(&engine_state);
        nu_parser::parse(
            &mut working_set,
            script_path.to_str(),
            std::fs::read(script_path.clone()).unwrap().as_slice(),
            false,
        );

        script_path.pop();
        script_path.push("foo.nu");
        let span_foo = working_set
            .get_span_for_filename(script_path.to_str().unwrap())
            .unwrap();
        assert!(working_set.find_block_by_span(span_foo).is_some())
    }

    #[rstest]
    #[case::variable(
        "workspace/foo.nu", (3, 5),
        serde_json::json!([make_highlight(3, 3, 3, 8), make_highlight(1, 4, 1, 9)])
    )]
    #[case::module_alias_first(
        "goto/use_module.nu", (1, 26),
        serde_json::json!([make_highlight(1, 25, 1, 33), make_highlight(2, 30, 2, 38)])
    )]
    #[case::module_alias_second(
        "goto/use_module.nu", (0, 10),
        serde_json::json!([make_highlight(0, 4, 0, 13), make_highlight(1, 12, 1, 21)])
    )]
    #[case::module_record_first(
        "workspace/baz.nu", (8, 0),
        serde_json::json!([make_highlight(6, 26, 6, 33), make_highlight(8, 1, 8, 8)])
    )]
    #[case::module_record_second(
        "workspace/baz.nu", (10, 7),
        serde_json::json!([make_highlight(10, 4, 10, 12), make_highlight(11, 1, 11, 8)])
    )]
    // Regression tests for https://github.com/nushell/nushell/pull/16696
    #[case::export_def_with_attributes(
        "workspace/foo.nu", (27, 3),
        serde_json::json!([
            make_highlight(0, 0, 0, 10),
            make_highlight(6, 0, 6, 11),
            make_highlight(10, 4, 10, 14),
            make_highlight(27, 2, 27, 13),
            make_highlight(34, 0, 34, 10),
        ])
    )]
    #[case::export_extern_with_attributes(
        "workspace/foo.nu", (30, 3),
        serde_json::json!([make_highlight(30, 2, 30, 15), make_highlight(37, 0, 37, 13)])
    )]
    #[case::let_shorthand_use(
        "patterns/destructure.nu", (1, 8),
        serde_json::json!([make_highlight(0, 6, 0, 10), make_highlight(1, 7, 1, 11)])
    )]
    #[case::let_shorthand_declaration(
        "patterns/destructure.nu", (0, 7),
        serde_json::json!([make_highlight(0, 6, 0, 10), make_highlight(1, 7, 1, 11)])
    )]
    #[case::let_renamed_field(
        "patterns/destructure.nu", (0, 20),
        serde_json::json!([make_highlight(0, 19, 0, 24), make_highlight(1, 13, 1, 18)])
    )]
    #[case::match_arm(
        "patterns/destructure.nu", (2, 16),
        serde_json::json!([make_highlight(2, 16, 2, 17), make_highlight(2, 33, 2, 34)])
    )]
    #[case::match_rest(
        "patterns/destructure.nu", (2, 23),
        serde_json::json!([make_highlight(2, 22, 2, 26), make_highlight(2, 36, 2, 40)])
    )]
    #[case::closure_parameter(
        "patterns/destructure.nu", (3, 25),
        serde_json::json!([make_highlight(3, 20, 3, 21), make_highlight(3, 25, 3, 26)])
    )]
    #[case::default_value(
        "patterns/destructure.nu", (5, 8),
        serde_json::json!([make_highlight(4, 6, 4, 10), make_highlight(5, 7, 5, 11)])
    )]
    fn document_highlight_request(
        #[case] filename: &str,
        #[case] cursor_position: (u32, u32),
        #[case] expected: serde_json::Value,
    ) {
        let mut script = FIXTURES.clone();
        script.push("lsp");
        script.push(filename);
        let script = path_to_uri(script);

        let (client_connection, _recv) = initialize_language_server(None, None);
        open_unchecked(&client_connection, script.clone());

        let (line, character) = cursor_position;
        let message = send_document_highlight_request(&client_connection, script, line, character);
        let Message::Response(r) = message else {
            panic!("unexpected message type");
        };
        assert_json_eq!(r.response_result.unwrap(), expected);
    }

    #[rstest]
    #[case::shorthand(
        (1, 8),
        vec![
            serde_json::json!({"range": make_range(0, 5, 0, 10), "newText": "name: $new"}),
            make_text_edit(1, 7, 1, 11),
        ]
    )]
    #[case::renamed_field((1, 14), vec![make_text_edit(0, 19, 0, 24), make_text_edit(1, 13, 1, 18)])]
    #[case::shorthand_with_default(
        (5, 8),
        vec![
            serde_json::json!({"range": make_range(4, 5, 4, 10), "newText": "port: $new"}),
            make_text_edit(5, 7, 5, 11),
        ]
    )]
    #[case::match_arm((2, 33), vec![make_text_edit(2, 16, 2, 17), make_text_edit(2, 33, 2, 34)])]
    #[case::assignment(
        (8, 2),
        vec![
            make_text_edit(6, 4, 6, 5),
            serde_json::json!({"range": make_range(7, 1, 7, 3), "newText": "m: $new"}),
            make_text_edit(8, 2, 8, 3),
        ]
    )]
    fn rename_pattern_variable(
        #[case] position: (u32, u32),
        #[case] expected_changes: Vec<serde_json::Value>,
    ) {
        let mut script = FIXTURES.clone();
        script.push("lsp/patterns/destructure.nu");
        let script = path_to_uri(&script);

        // Without a workspace folder, only the current file is searched.
        let (client_connection, _recv) = initialize_language_server(None, None);
        open_unchecked(&client_connection, script.clone());

        let (line, character) = position;
        let messages = send_rename_prepare_request(
            &client_connection,
            script.clone(),
            line,
            character,
            1,
            false,
        );
        assert!(matches!(messages.as_slice(), [Message::Response(_)]));

        let Message::Response(r) =
            send_rename_request(&client_connection, script.clone(), line, character)
        else {
            panic!("unexpected message type");
        };
        let changes = r.response_result.unwrap()["changes"][script.to_string()].clone();
        assert_json_eq!(changes, serde_json::Value::Array(expected_changes));
    }

    #[rstest]
    #[case::after_var_decl("let foo = 1; $foo", 7, make_range(0, 4, 0, 7), vec![make_text_edit(0, 4, 0, 7), make_text_edit(0, 14, 0, 17)])]
    #[case::after_var_ref_at_eof("let foo = 1; $foo", 17, make_range(0, 14, 0, 17), vec![make_text_edit(0, 4, 0, 7), make_text_edit(0, 14, 0, 17)])]
    #[case::after_utf8_var("let café = 1; $café", 8, make_range(0, 4, 0, 8), vec![make_text_edit(0, 4, 0, 8), make_text_edit(0, 15, 0, 19)])]
    fn prepare_rename_accepts_cursor_at_end_of_identifier(
        #[case] file_content: &str,
        #[case] character: u32,
        #[case] expected_prepare: serde_json::Value,
        #[case] expected_changes: Vec<serde_json::Value>,
    ) {
        let (client_connection, _recv) = initialize_language_server(None, None);
        let mut script = FIXTURES.clone();
        script.push("lsp/rename_end.nu");
        let script = path_to_uri(&script);

        let _ = open(
            &client_connection,
            script.clone(),
            Some(file_content.into()),
        );

        let messages =
            send_rename_prepare_request(&client_connection, script.clone(), 0, character, 1, false);
        let response = messages
            .into_iter()
            .find_map(|message| match message {
                Message::Response(response) => Some(response),
                _ => None,
            })
            .expect("no response to prepareRename");

        let value = response
            .response_result
            .unwrap_or_else(|err| panic!("prepareRename failed at end of identifier: {err:?}"));
        assert_json_eq!(value, expected_prepare);

        let Message::Response(r) =
            send_rename_request(&client_connection, script.clone(), 0, character)
        else {
            panic!("unexpected message type");
        };
        let mut changes = r.response_result.unwrap()["changes"][script.to_string()]
            .as_array()
            .expect("no edits for the rename")
            .clone();
        changes.sort_by_key(|edit| {
            let start = &edit["range"]["start"];
            (start["line"].as_u64(), start["character"].as_u64())
        });
        assert_json_eq!(changes, expected_changes);
    }

    #[test]
    fn prepare_rename_rejects_whitespace_past_identifier_with_clear_error() {
        let (client_connection, _recv) = initialize_language_server(None, None);
        let mut script = FIXTURES.clone();
        script.push("lsp/rename_ws.nu");
        let script = path_to_uri(&script);

        let _ = open(
            &client_connection,
            script.clone(),
            Some("let foo = 1".into()),
        );

        // Position 8 is on the space after `foo` (one char past `foo`'s end at 7).
        let messages =
            send_rename_prepare_request(&client_connection, script.clone(), 0, 8, 1, false);
        let response = messages
            .into_iter()
            .find_map(|message| match message {
                Message::Response(response) => Some(response),
                _ => None,
            })
            .expect("no response to prepareRename");

        let err = response
            .response_result
            .expect_err("expected error on whitespace past identifier");
        assert!(
            err.message
                .contains("No variable or command found at cursor position."),
            "unexpected error message: {}",
            err.message
        );
    }
}
