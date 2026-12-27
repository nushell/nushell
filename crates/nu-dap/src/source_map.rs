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

/// Name of the source nu-dap parses to call the entry point with the launch
/// arguments, such as `main bob` (see `engine::call_entry`).
pub(crate) const ENTRY_CALL_SOURCE: &str = "<entry-call>";

#[derive(Debug, Clone)]
pub(crate) struct SourcePos {
    pub file: FileId,
    pub line: u64,   // 1-based
    pub column: u64, // 1-based, in UTF-16 code units
}

/// Sparse index entry for a non-ASCII character or invalid UTF-8 sequence.
/// Bytes outside these spans are pure ASCII (1 byte = 1 UTF-16 code unit).
struct NonAsciiSpan {
    start: usize,
    end: usize,
    utf16_before: usize,
    utf16_after: usize,
}

struct FileIndex {
    file: FileId,
    span_start: usize,
    span_end: usize,
    /// Byte offsets, relative to file start, where each line begins.
    line_starts: Vec<usize>,
    /// Cached byte length of the source file.
    content_len: usize,
    /// Sparse non-ASCII/invalid-UTF-8 spans sorted by `start`.
    /// Empty for pure ASCII files (zero heap allocation).
    non_ascii: Vec<NonAsciiSpan>,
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
                content_len: content.len(),
                non_ascii: build_non_ascii_spans(content),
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
    /// UTF-8 byte offsets. Clamps bounds so malformed/stale spans cannot panic.
    fn column(fi: &FileIndex, rel: usize, line_start: usize) -> u64 {
        let end = rel.min(fi.content_len);
        let start = line_start.min(end);
        let units =
            utf16_offset(&fi.non_ascii, end).saturating_sub(utf16_offset(&fi.non_ascii, start));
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

/// Build a sparse index of non-ASCII characters and invalid UTF-8 sequences in
/// one linear pass. Memory scales with the count of non-ASCII sequences rather
/// than total file length (0 bytes allocated for pure ASCII sources).
fn build_non_ascii_spans(content: &[u8]) -> Vec<NonAsciiSpan> {
    if content.is_ascii() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut byte_pos = 0usize;
    let mut utf16_pos = 0usize;
    for chunk in content.utf8_chunks() {
        for ch in chunk.valid().chars() {
            let byte_len = ch.len_utf8();
            let utf16_len = ch.len_utf16();
            if !ch.is_ascii() {
                spans.push(NonAsciiSpan {
                    start: byte_pos,
                    end: byte_pos + byte_len,
                    utf16_before: utf16_pos,
                    utf16_after: utf16_pos + utf16_len,
                });
            }
            byte_pos += byte_len;
            utf16_pos += utf16_len;
        }
        let inv = chunk.invalid();
        if !inv.is_empty() {
            // Lossy decoding maps each invalid UTF-8 chunk to one U+FFFD (1 UTF-16 unit).
            spans.push(NonAsciiSpan {
                start: byte_pos,
                end: byte_pos + inv.len(),
                utf16_before: utf16_pos,
                utf16_after: utf16_pos + 1,
            });
            byte_pos += inv.len();
            utf16_pos += 1;
        }
    }
    spans
}

/// Convert a byte offset within a file to its cumulative UTF-16 code-unit offset
/// in O(log K) where K is the number of non-ASCII sequences in the file.
fn utf16_offset(spans: &[NonAsciiSpan], pos: usize) -> usize {
    if spans.is_empty() {
        return pos;
    }
    let idx = spans.partition_point(|s| s.start <= pos);
    if idx == 0 {
        return pos;
    }
    let prev = &spans[idx - 1];
    if pos < prev.end {
        prev.utf16_before
    } else {
        prev.utf16_after + (pos - prev.end)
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

        // Out-of-bounds rel clamps cleanly to end-of-file lossy UTF-16 length + 1.
        let fi = &map.indexed[0];
        let eof_col = String::from_utf8_lossy(raw).encode_utf16().count() as u64 + 1;
        assert_eq!(SourceMap::column(fi, fi.content_len + 99, 0), eof_col);
    }

    #[test]
    fn sparse_index_stays_compact_for_large_files_and_fast_for_long_lines() {
        // Large ASCII file with a single non-ASCII character stores only 1 span entry.
        let mut large = vec![b'a'; 1_000_000];
        large.extend_from_slice("🦀; print $x".as_bytes());
        let (large_map, large_span) = map_for_bytes(&large);
        assert_eq!(large_map.indexed[0].non_ascii.len(), 1);
        let offset = large.windows(5).position(|w| w == b"print").unwrap();
        let pos = large_map
            .resolve(Span::new(
                large_span.start + offset,
                large_span.start + offset + 5,
            ))
            .unwrap();
        // 1_000_000 ASCII bytes + 2 UTF-16 units for 🦀 + 2 bytes ("; ") + 1-based = 1_000_005
        assert_eq!(pos.column, 1_000_005);

        // Long minified non-ASCII single line resolves O(log K) per lookup.
        let mut long = String::new();
        for _ in 0..4_000 {
            long.push_str("let x = \"🦀\"; ");
        }
        let (long_map, long_span) = map_for_bytes(long.as_bytes());
        let unit_bytes = "let x = \"🦀\"; ".len();
        let unit_utf16 = "let x = \"🦀\"; ".encode_utf16().count() as u64;
        for i in (0..4_000).step_by(200) {
            let off = i * unit_bytes;
            let pos = long_map
                .resolve(Span::new(long_span.start + off, long_span.start + off + 3))
                .unwrap();
            assert_eq!(pos.column, (i as u64) * unit_utf16 + 1);
        }

        // Incremental refresh across multiple files only indexes newly added files.
        let mut engine_state = EngineState::new();
        let mut map = SourceMap::new(FileTable::default());
        for idx in 0..5 {
            let mut ws = StateWorkingSet::new(&engine_state);
            let src = format!("let x = \"é{idx}\"; print $x");
            let fid = ws.add_file(&format!("file_{idx}.nu"), src.as_bytes());
            let fspan = ws.get_span_for_file(fid);
            engine_state.merge_delta(ws.render()).expect("merge");
            map.refresh(&engine_state);
            let off = src.find("print").unwrap();
            let p = map
                .resolve(Span::new(fspan.start + off, fspan.start + off + 5))
                .unwrap();
            assert_eq!((p.line, p.column), (1, 15));
        }
        assert_eq!(map.indexed.len(), 5);
    }
}
