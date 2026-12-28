//! Maps nu `Span`s to (file, 1-based line, 1-based UTF-16 column).
//!
//! `EngineState::files()` holds every parsed source with a `covered_span`
//! locating it in nu's global span space. Line starts are indexed per file
//! once, lazily; positions are reported against the [`FileId`] the path
//! interned to (see [`crate::file_table`]).
//!
//! The source nu-dap synthesizes to call the entry point,
//! [`ENTRY_CALL_SOURCE`], is no file a client can open, so its spans resolve
//! to no position: nothing stops there, and its frame carries no source.

use crate::file_table::{FileId, FileTable};
use nu_protocol::Span;
use nu_protocol::engine::EngineState;
use std::sync::Arc;

/// Name of the source nu-dap parses to call the entry point with the launch
/// arguments, such as `main bob` (see `engine::call_entry`).
pub(crate) const ENTRY_CALL_SOURCE: &str = "<entry-call>";

#[derive(Debug, Clone)]
pub(crate) struct SourcePos {
    pub file: FileId,
    pub line: u64,   // 1-based
    pub column: u64, // 1-based, in UTF-16 code units
}

struct FileIndex {
    file: FileId,
    span_start: usize,
    span_end: usize,
    /// Byte offsets, relative to file start, where each line begins.
    line_starts: Vec<usize>,
    /// Shared reference to the file bytes for UTF-16 column conversion.
    content: Arc<[u8]>,
}

/// An [`ENTRY_CALL_SOURCE`]: where it sits in nu's span space, and its text.
struct EntryCall {
    span_start: usize,
    span_end: usize,
    text: String,
}

pub(crate) struct SourceMap {
    files: FileTable,
    indexed: Vec<FileIndex>,
    entry_calls: Vec<EntryCall>,
    /// Number of `EngineState::files()` entries already indexed. That list only
    /// grows within a run, so `refresh` skips straight to the new ones.
    seen: usize,
}

impl SourceMap {
    /// `files` must be the session's table, so ids agree with the ones
    /// breakpoints were interned under.
    pub(crate) fn new(files: FileTable) -> Self {
        Self {
            files,
            indexed: Vec::new(),
            entry_calls: Vec::new(),
            seen: 0,
        }
    }

    /// Index any files added since the last call. Runs per instruction, so it
    /// must stay cheap.
    pub(crate) fn refresh(&mut self, engine_state: &EngineState) {
        for cached in engine_state.files().skip(self.seen) {
            self.seen += 1;
            let content: &[u8] = &cached.content;
            if &*cached.name == ENTRY_CALL_SOURCE {
                self.entry_calls.push(EntryCall {
                    span_start: cached.covered_span.start,
                    span_end: cached.covered_span.end,
                    text: String::from_utf8_lossy(content).into_owned(),
                });
                continue;
            }
            let file = self.files.intern(&*cached.name);
            let mut line_starts = vec![0usize];
            for (i, b) in content.iter().enumerate() {
                if *b == b'\n' {
                    line_starts.push(i + 1);
                }
            }
            self.indexed.push(FileIndex {
                file,
                span_start: cached.covered_span.start,
                span_end: cached.covered_span.end,
                line_starts,
                content: cached.content.clone(),
            });
        }
    }

    /// Canonical path of `id`, for display and for the DAP `Source` a client
    /// needs in order to open the file.
    pub(crate) fn path(&self, id: FileId) -> String {
        self.files.path(id)
    }

    pub(crate) fn resolve(&self, span: Span) -> Option<SourcePos> {
        let fi = self.containing(span)?;
        let rel = span.start - fi.span_start;
        let idx = Self::line_index(&fi.line_starts, rel);
        Some(SourcePos {
            file: fi.file,
            line: (idx + 1) as u64,
            column: Self::column(fi, rel, fi.line_starts[idx]),
        })
    }

    /// Like `resolve`, but only for valid *stop locations*: non-empty spans
    /// confined to one line. Structural glue (drain/load-empty/return) carries
    /// the whole block's span, which would make stepping jump around.
    pub(crate) fn resolve_steppable(&self, span: Span) -> Option<SourcePos> {
        if span.end <= span.start {
            return None; // empty / synthetic (Span::unknown is 0..0)
        }
        let fi = self.containing(span)?;
        let rel_start = span.start - fi.span_start;
        // Last byte of the span, clamped to this file.
        let rel_end = (span.end - 1).min(fi.span_end - 1) - fi.span_start;
        let start_idx = Self::line_index(&fi.line_starts, rel_start);
        if start_idx != Self::line_index(&fi.line_starts, rel_end) {
            return None; // multi-line: structural, not steppable
        }
        Some(SourcePos {
            file: fi.file,
            line: (start_idx + 1) as u64,
            column: Self::column(fi, rel_start, fi.line_starts[start_idx]),
        })
    }

    /// The text of the entry-point call `span` is in, to name its frame by.
    pub(crate) fn entry_call_text(&self, span: Span) -> Option<&str> {
        self.entry_calls
            .iter()
            .find(|call| span.start >= call.span_start && span.start < call.span_end)
            .map(|call| call.text.as_str())
    }

    /// The indexed file whose global span range covers `span`.
    fn containing(&self, span: Span) -> Option<&FileIndex> {
        self.indexed
            .iter()
            .find(|fi| span.start >= fi.span_start && span.start < fi.span_end)
    }

    /// DAP columns are measured in 1-based UTF-16 code units while spans use
    /// UTF-8 byte offsets. Invalid UTF-8 counts as one U+FFFD per bad sequence,
    /// as a lossy decode shows it.
    fn column(fi: &FileIndex, rel: usize, line_start: usize) -> u64 {
        let line = fi.content.get(line_start..rel).unwrap_or_default();
        let units: usize = line
            .utf8_chunks()
            .map(|c| c.valid().encode_utf16().count() + usize::from(!c.invalid().is_empty()))
            .sum();
        units as u64 + 1
    }

    /// Index of the last line start <= `rel`.
    fn line_index(line_starts: &[usize], rel: usize) -> usize {
        match line_starts.binary_search(&rel) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::engine::StateWorkingSet;
    use rstest::rstest;

    fn map_for_bytes(source: &[u8]) -> (SourceMap, Span) {
        let mut engine_state = EngineState::new();
        let mut working_set = StateWorkingSet::new(&engine_state);
        let file_id = working_set.add_file("test.nu", source);
        let span = working_set.get_span_for_file(file_id);
        engine_state
            .merge_delta(working_set.render())
            .expect("merge delta");
        let mut map = SourceMap::new(FileTable::default());
        map.refresh(&engine_state);
        (map, span)
    }

    #[rstest]
    #[case::ascii("let x = \"a\"; print $x", 1, 14)]
    #[case::accent("let x = \"é\"; print $x", 1, 14)]
    #[case::emoji("let x = \"🦀\"; print $x", 1, 15)]
    #[case::multiline("let a = 1\nlet x = \"🦀\"; print $x", 2, 15)]
    #[case::crlf("let a = 1\r\nlet x = \"é\"; print $x", 2, 14)]
    fn columns_are_utf16_code_units(
        #[case] source: &str,
        #[case] expected_line: u64,
        #[case] expected_col: u64,
    ) {
        let (map, file_span) = map_for_bytes(source.as_bytes());
        let offset = source.find("print").unwrap();
        let span = Span::new(file_span.start + offset, file_span.start + offset + 5);

        let pos = map.resolve(span).unwrap();
        assert_eq!(pos.line, expected_line);
        assert_eq!(pos.column, expected_col, "resolve column in {source:?}");

        let step_pos = map.resolve_steppable(span).unwrap();
        assert_eq!(step_pos.line, expected_line);
        assert_eq!(
            step_pos.column, expected_col,
            "resolve_steppable column in {source:?}"
        );
    }

    #[rstest]
    #[case::single_invalid_byte(b"let x = \xff; print $x")]
    #[case::truncated_four_byte_lead(b"let x = \xf0\x9f; print $x")]
    #[case::invalid_multibyte_sequence(b"let x = \xe2\x28\xa1; print $x")]
    #[case::stray_continuation_run(b"let x = \x80\x80\x80; print $x")]
    fn malformed_utf8_matches_lossy_utf16_columns(#[case] raw: &[u8]) {
        let (map, file_span) = map_for_bytes(raw);
        let offset = raw.windows(5).position(|w| w == b"print").unwrap();
        let span = Span::new(file_span.start + offset, file_span.start + offset + 5);
        let expected_col = String::from_utf8_lossy(&raw[..offset])
            .encode_utf16()
            .count() as u64
            + 1;

        let pos = map.resolve(span).unwrap();
        assert_eq!((pos.line, pos.column), (1, expected_col));

        let step_pos = map.resolve_steppable(span).unwrap();
        assert_eq!((step_pos.line, step_pos.column), (1, expected_col));
    }
}
