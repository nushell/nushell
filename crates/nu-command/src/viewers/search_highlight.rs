use fancy_regex::Regex;
use nu_ansi_term::Style;
use nu_color_config::StyleComputer;
use nu_protocol::{
    PipelineMetadata, Record, SearchHighlight, Span, Value,
    engine::{EngineState, Stack},
};
use std::fmt::Write;

/// Highlights what `find` searched for in values that are about to be shown.
pub struct SearchHighlighter {
    regex: Regex,
    columns: Vec<String>,
    last_match_only: bool,
    string_style: Style,
    highlight_style: Style,
}

impl SearchHighlighter {
    /// Returns `None` if there is nothing to highlight. That includes an invalid regex, which can
    /// only come from `metadata set`.
    pub fn new(
        metadata: Option<&PipelineMetadata>,
        engine_state: &EngineState,
        stack: &Stack,
        span: Span,
    ) -> Option<Self> {
        let SearchHighlight {
            regex,
            columns,
            last_match_only,
        } = metadata?.search_highlight()?;
        let regex = engine_state.compile_regex(&regex, span).ok()?;

        let style_computer = StyleComputer::from_config(engine_state, stack);
        // Search results all use the same style. This sample string is passed into user-written
        // code (the closure that may or may not be defined for "string").
        let sample = Value::string("search result", span);

        Some(Self {
            regex,
            columns,
            last_match_only,
            string_style: style_computer.compute("string", &sample),
            highlight_style: style_computer.compute("search_result", &sample),
        })
    }

    /// Highlight the matches in strings, also in lists and records.
    pub fn highlight(&self, value: &mut Value) {
        self.highlight_in(value, &self.columns);
    }

    /// Highlight the matches in the searched columns.
    pub fn highlight_record(&self, record: &mut Record) {
        self.highlight_columns(record, &self.columns);
    }

    fn highlight_columns(&self, record: &mut Record, columns: &[String]) {
        for (column, value) in record.iter_mut() {
            if columns.is_empty() || columns.contains(column) {
                self.highlight_in(value, &[]);
            }
        }
    }

    fn highlight_in(&self, value: &mut Value, columns: &[String]) {
        match value {
            Value::Record { val: record, .. } => self.highlight_columns(record.to_mut(), columns),
            Value::List { vals, .. } => {
                for value in vals.to_mut() {
                    self.highlight_in(value, &[]);
                }
            }
            Value::String { val, .. } => {
                if self.regex.is_match(val).unwrap_or(false) {
                    // Unlike `strip_ansi_unlikely`, this keeps tabs in text without escapes.
                    let text = nu_utils::strip_ansi_string_unlikely(std::mem::take(val));
                    *val = self.highlight_text(&text);
                }
            }
            _ => {}
        }
    }

    fn highlight_text(&self, text: &str) -> String {
        let mut highlighted = String::with_capacity(text.len());
        let mut end = 0;
        let mut write_match = |found: fancy_regex::Match<'_>| {
            let _ = write!(
                highlighted,
                "{}{}",
                self.string_style.paint(&text[end..found.start()]),
                self.highlight_style.paint(found.as_str())
            );
            end = found.end();
        };

        let matches = self.regex.find_iter(text).filter_map(Result::ok);
        if self.last_match_only {
            if let Some(found) = matches.last() {
                write_match(found);
            }
        } else {
            for found in matches {
                write_match(found);
            }
        }

        let _ = write!(highlighted, "{}", self.string_style.paint(&text[end..]));
        highlighted
    }
}
