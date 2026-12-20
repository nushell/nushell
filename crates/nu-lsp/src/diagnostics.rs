use crate::{LanguageServer, span_to_range};
use lsp_types::{
    Diagnostic, DiagnosticSeverity, PublishDiagnosticsParams, Uri,
    notification::{Notification, PublishDiagnostics},
};
use miette::{IntoDiagnostic, Result, miette};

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
        for err in working_set.parse_errors.iter() {
            // Parsing imported modules can add errors with spans in those files.
            let diagnostic_span = err.one_line_span();
            if !span.contains_span(diagnostic_span) {
                continue;
            }
            let message = err.one_line_message();

            diagnostics.diagnostics.push(Diagnostic {
                range: span_to_range(&diagnostic_span, file, span.start),
                severity: Some(DiagnosticSeverity::ERROR),
                message,
                ..Default::default()
            });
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

    #[test]
    fn publish_diagnostics_only_for_current_file() {
        let (client_connection, _recv) = initialize_language_server(None, None);

        let mut script = FIXTURES.clone();
        script.push("lsp/diagnostics");
        script.push("pwd.nu");
        let script = path_to_uri(&script);

        let mut broken = FIXTURES.clone();
        broken.push("lsp/notifications/issue_11522.nu");
        let text = format!("use '{}'", broken.display());

        let notification = open(&client_connection, script.clone(), Some(text)).unwrap();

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

    #[test]
    fn keep_local_errors_after_broken_import() {
        let (client, _recv) = initialize_language_server(None, None);
        let script = path_to_uri(FIXTURES.join("lsp/diagnostics/pwd.nu"));
        let broken = FIXTURES.join("lsp/notifications/issue_11522.nu");
        let text = format!("use '{}'\n$no_such_var", broken.display());
        let notification = open(&client, script, Some(text)).unwrap();
        let diagnostics = notification.params["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0]["severity"], 1);
        assert_eq!(diagnostics[0]["range"]["start"]["line"], 1);
    }
}
