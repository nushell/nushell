use crate::{LanguageServer, path_to_uri, span_to_range};
use lsp_textdocument::FullTextDocument;
use lsp_types::{
    Diagnostic, DiagnosticRelatedInformation, DiagnosticSeverity, Location,
    PublishDiagnosticsParams, Uri,
    notification::{Notification, PublishDiagnostics},
};
use miette::{IntoDiagnostic, Result, miette};
use std::collections::HashMap;
use std::path::Path;

impl LanguageServer {
    pub(crate) fn publish_diagnostics_for_file(&mut self, uri: Uri) -> Result<()> {
        let mut engine_state = self.new_engine_state(Some(&uri));
        engine_state.generate_nu_constant();

        let Some((_, span, working_set)) = self.parse_file(&mut engine_state, &uri, true) else {
            return Ok(());
        };

        let mut diagnostics = PublishDiagnosticsParams {
            uri: uri.clone(),
            diagnostics: Vec::new(),
            version: None,
        };

        let docs = match self.docs.lock() {
            Ok(it) => it,
            Err(err) => return Err(miette!(err.to_string())),
        };
        let file = docs
            .get_document(&uri)
            .ok_or_else(|| miette!("\nFailed to get document"))?;

        let mut imported_diag_idx: HashMap<(usize, usize), usize> = HashMap::new();

        for err in working_set.parse_errors.iter() {
            let diagnostic_span = err.one_line_span();
            let message = err.one_line_message();

            if span.contains_span(diagnostic_span) {
                diagnostics.diagnostics.push(Diagnostic {
                    range: span_to_range(&diagnostic_span, file, span.start),
                    severity: Some(DiagnosticSeverity::ERROR),
                    message,
                    ..Default::default()
                });
                continue;
            }

            // Map errors from imported/sourced files onto the import span in the open file,
            // with `related_information` linking to the real location in the imported file.
            let Some(import_span) = working_set.import_span_for(diagnostic_span) else {
                continue;
            };
            if !span.contains_span(import_span) {
                continue;
            }

            let related = working_set
                .files()
                .find(|f| f.covered_span.contains_span(diagnostic_span))
                .and_then(|cached_file| {
                    let path = Path::new(&*cached_file.name);
                    path.is_file().then(|| {
                        let text = String::from_utf8_lossy(&cached_file.content).into_owned();
                        let doc = FullTextDocument::new("nu".to_string(), 0, text);
                        DiagnosticRelatedInformation {
                            location: Location {
                                uri: path_to_uri(path),
                                range: span_to_range(
                                    &diagnostic_span,
                                    &doc,
                                    cached_file.covered_span.start,
                                ),
                            },
                            message: message.clone(),
                        }
                    })
                });

            let import_key = (import_span.start, import_span.end);
            if let Some(&diag_idx) = imported_diag_idx.get(&import_key) {
                if let Some(info) = related {
                    diagnostics.diagnostics[diag_idx]
                        .related_information
                        .get_or_insert_with(Vec::new)
                        .push(info);
                }
            } else {
                let diag_idx = diagnostics.diagnostics.len();
                imported_diag_idx.insert(import_key, diag_idx);
                diagnostics.diagnostics.push(Diagnostic {
                    range: span_to_range(&import_span, file, span.start),
                    severity: Some(DiagnosticSeverity::ERROR),
                    message: format!("Error in imported file: {message}"),
                    related_information: related.map(|info| vec![info]),
                    ..Default::default()
                });
            }
        }

        for warn in working_set.parse_warnings.iter() {
            let diagnostic_span = warn.span();
            if !span.contains_span(diagnostic_span) {
                continue;
            }
            let message = warn.to_string();

            diagnostics.diagnostics.push(Diagnostic {
                range: span_to_range(&diagnostic_span, file, span.start),
                severity: Some(DiagnosticSeverity::WARNING),
                message,
                ..Default::default()
            });
        }

        self.connection
            .sender
            .send(lsp_server::Message::Notification(
                lsp_server::Notification::new(PublishDiagnostics::METHOD.to_string(), diagnostics),
            ))
            .into_diagnostic()
    }
}

#[cfg(test)]
mod tests {
    use crate::path_to_uri;
    use crate::tests::{initialize_language_server, open, open_unchecked, update};
    use assert_json_diff::assert_json_eq;
    use nu_test_support::prelude::*;
    use rstest::rstest;

    #[rstest]
    #[case::file_with_no_issues("pwd.nu", None, serde_json::json!([]))]
    #[case::file_fixed_by_update("var.nu", Some(("$env", lsp_types::Range {
        start: lsp_types::Position { line: 0, character: 6 },
        end: lsp_types::Position { line: 0, character: 30 },
    })), serde_json::json!([]))]
    #[case::variable_does_not_exist("var.nu", None, serde_json::json!([{
        "range": {
            "start": { "line": 0, "character": 6 },
            "end": { "line": 0, "character": 30 }
        },
        "message": "Variable not found.",
        "severity": 1
    }]))]
    #[case::unknown_source_column("spec_column.nu", None, serde_json::json!([{
        "range": {
            "start": { "line": 1, "character": 37 },
            "end": { "line": 1, "character": 40 }
        },
        "message": "`git-refs` has no column `nam`.", // spellchecker:disable-line
        "severity": 1
    }]))]
    #[case::parse_time_eval_errors("parse_time_eval.nu", None, serde_json::json!([{
        "range": {
            "start": { "line": 1, "character": 7 },
            "end": { "line": 1, "character": 12 }
        },
        "message": "Not a constant: Value is not a parse-time constant",
        "severity": 1
    }, {
        "range": {
            "start": { "line": 2, "character": 19 },
            "end": { "line": 2, "character": 27 }
        },
        "message": "Not a const command: This command cannot run at parse time.",
        "severity": 1
    }, {
        "range": {
            "start": { "line": 3, "character": 10 },
            "end": { "line": 3, "character": 13 }
        },
        "message": "Incorrect value: Range must be bounded",
        "severity": 1
    }]))]
    fn publish_diagnostics(
        #[case] filename: &str,
        #[case] update_op: Option<(&str, lsp_types::Range)>,
        #[case] expected_diagnostics: serde_json::Value,
    ) {
        let (client_connection, _recv) = initialize_language_server(None, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/diagnostics");
        script.push(filename);
        let script = path_to_uri(&script);

        let mut notification = open_unchecked(&client_connection, script.clone());
        // For files that need fixing, open first then update
        if let Some((text, range)) = update_op {
            notification = update(
                &client_connection,
                script.clone(),
                String::from(text),
                Some(range),
            );
        };

        assert_json_eq!(
            notification,
            serde_json::json!({
                "method": "textDocument/publishDiagnostics",
                "params": {
                    "uri": script,
                    "diagnostics": expected_diagnostics
                }
            })
        );
    }

    #[rstest]
    #[case::untitled("untitled:Untitled-1")]
    #[case::with_authority("vscode-vfs://github/org/repo/script.nu")]
    fn publish_diagnostics_for_virtual_document(#[case] uri: &str) {
        use std::str::FromStr;

        let (client_connection, _recv) = initialize_language_server(None, None);
        let uri = lsp_types::Uri::from_str(uri).unwrap();
        let notification = crate::tests::open(
            &client_connection,
            uri.clone(),
            Some(String::from("let x = 1\n$missing")),
        )
        .expect("server should handle non-file URI without panicking");

        assert_json_eq!(
            notification,
            serde_json::json!({
                "method": "textDocument/publishDiagnostics",
                "params": {
                    "uri": uri,
                    "diagnostics": [{
                        "range": {
                            "start": { "line": 1, "character": 0 },
                            "end": { "line": 1, "character": 8 }
                        },
                        "message": "Variable not found.",
                        "severity": 1
                    }]
                }
            })
        );
    }

    #[test]
    fn imported_errors_report_on_import_statement_with_related_info() {
        let broken_path = FIXTURES.join("lsp/notifications/issue_11522.nu");

        // 1. Broken `use` plus a local error on line 1.
        let (client, _recv) = initialize_language_server(None, None);
        let script = path_to_uri(FIXTURES.join("lsp/diagnostics/pwd.nu"));
        let text = format!("use '{}'\n$no_such_var", broken_path.display());
        let notification = open(&client, script, Some(text)).unwrap();
        let diagnostics = notification.params["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 2);
        assert_eq!(diagnostics[0]["range"]["start"]["line"], 0);
        assert_eq!(diagnostics[0]["severity"], 1);
        assert_eq!(
            diagnostics[0]["message"],
            "Error in imported file: Unclosed delimiter."
        );
        let related = diagnostics[0]["relatedInformation"].as_array().unwrap();
        assert!(!related.is_empty());
        assert!(
            related[0]["location"]["uri"]
                .as_str()
                .unwrap()
                .ends_with("/issue_11522.nu")
        );
        assert_eq!(related[0]["location"]["range"]["start"]["line"], 5);
        assert_eq!(diagnostics[1]["range"]["start"]["line"], 1);
        assert_eq!(diagnostics[1]["message"], "Variable not found.");

        // 2. Broken `source`.
        let (client, _recv) = initialize_language_server(None, None);
        let script = path_to_uri(FIXTURES.join("lsp/diagnostics/pwd.nu"));
        let text = format!("source '{}'", broken_path.display());
        let notification = open(&client, script, Some(text)).unwrap();
        let diagnostics = notification.params["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0]["range"]["start"]["line"], 0);
        assert_eq!(
            diagnostics[0]["message"],
            "Error in imported file: Unclosed delimiter."
        );
        let related = diagnostics[0]["relatedInformation"].as_array().unwrap();
        assert!(
            related[0]["location"]["uri"]
                .as_str()
                .unwrap()
                .ends_with("/issue_11522.nu")
        );
        assert_eq!(related[0]["location"]["range"]["start"]["line"], 5);

        // 3. Circular import `cycle_a.nu` -> `cycle_b.nu` -> `cycle_a.nu`.
        let (client, _recv) = initialize_language_server(None, None);
        let a_uri = path_to_uri(FIXTURES.join("lsp/diagnostics/cycle_a.nu"));
        let notification = open_unchecked(&client, a_uri);
        let diagnostics = notification.params["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0]["range"]["start"]["line"], 0);
        assert_eq!(
            diagnostics[0]["message"],
            "Error in imported file: Circular import."
        );
        let related = diagnostics[0]["relatedInformation"].as_array().unwrap();
        assert!(
            related[0]["location"]["uri"]
                .as_str()
                .unwrap()
                .ends_with("/cycle_b.nu")
        );
        assert_eq!(related[0]["location"]["range"]["start"]["line"], 0);
    }
}
