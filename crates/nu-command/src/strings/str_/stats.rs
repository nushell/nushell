use super::{GraphemeCounter, Utf8StreamOutcome, stream_utf8_chunks};
use nu_engine::command_prelude::*;
use nu_protocol::{PipelineMetadata, Signals};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone)]
pub struct StrStats;

impl Command for StrStats {
    fn name(&self) -> &str {
        "str stats"
    }

    fn signature(&self) -> Signature {
        Signature::build("str stats")
            .category(Category::Strings)
            .input_output_types(vec![(Type::String, Type::record())])
    }

    fn description(&self) -> &str {
        "Gather word count statistics on the text."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["count", "word", "character", "unicode", "wc"]
    }

    fn is_const(&self) -> bool {
        true
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        stats(engine_state, call, input)
    }

    fn run_const(
        &self,
        working_set: &StateWorkingSet,
        _stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        stats(working_set.permanent(), call, input)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Count the number of words in a string.",
                example: r#""There are seven words in this sentence" | str stats"#,
                result: Some(Value::test_record(record! {
                        "lines" =>     Value::test_int(1),
                        "words" =>     Value::test_int(7),
                        "bytes" =>     Value::test_int(38),
                        "chars" =>     Value::test_int(38),
                        "graphemes" => Value::test_int(38),
                        "unicode-width" => Value::test_int(38),
                })),
            },
            Example {
                description: "Counts unicode characters.",
                example: "'今天天气真好' | str stats",
                result: Some(Value::test_record(record! {
                        "lines" =>     Value::test_int(1),
                        "words" =>     Value::test_int(6),
                        "bytes" =>     Value::test_int(18),
                        "chars" =>     Value::test_int(6),
                        "graphemes" => Value::test_int(6),
                        "unicode-width" => Value::test_int(12),
                })),
            },
            Example {
                description: "Counts Unicode characters correctly in a string.",
                example: r#""Amélie Amelie" | str stats"#,
                result: Some(Value::test_record(record! {
                        "lines" =>     Value::test_int(1),
                        "words" =>     Value::test_int(2),
                        "bytes" =>     Value::test_int(15),
                        "chars" =>     Value::test_int(14),
                        "graphemes" => Value::test_int(13),
                        "unicode-width" => Value::test_int(13),
                })),
            },
        ]
    }
}

fn stats(
    engine_state: &EngineState,
    call: &Call,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let span = call.head;
    // This doesn't match explicit nulls
    if let PipelineData::Empty = input {
        return Err(ShellError::PipelineEmpty { dst_span: span });
    }
    if let PipelineData::ByteStream(stream, metadata) = input {
        return stream_stats(stream, metadata, span, engine_state.signals());
    }
    input.map(
        move |v| {
            let value_span = v.span();
            let type_ = v.get_type();
            // First, obtain the span. If this fails, propagate the error that results.
            if let Value::Error { error, .. } = v {
                return Value::error(*error, span);
            }
            // Now, check if it's a string.
            match v.coerce_into_string() {
                Ok(s) => counter(&s, span),
                Err(_) => Value::error(
                    ShellError::OnlySupportsThisInputType {
                        exp_input_type: "string".into(),
                        wrong_type: type_.to_string(),
                        dst_span: span,
                        src_span: value_span,
                    },
                    span,
                ),
            }
        },
        engine_state.signals(),
    )
}

fn binary_type_error(
    head: Span,
    src_span: Span,
    metadata: Option<PipelineMetadata>,
) -> PipelineData {
    Value::error(
        ShellError::OnlySupportsThisInputType {
            exp_input_type: "string".into(),
            wrong_type: "binary".into(),
            dst_span: head,
            src_span,
        },
        head,
    )
    .into_pipeline_data_with_metadata(metadata)
}

fn stream_stats(
    stream: ByteStream,
    metadata: Option<PipelineMetadata>,
    span: Span,
    signals: &Signals,
) -> Result<PipelineData, ShellError> {
    let stream_span = stream.span();
    let mut acc = StatsAccumulator::new();

    // `allow_binary = true` matches legacy `Value::Binary::coerce_into_string`, which
    // UTF-8 decodes binary streams without trimming trailing newlines.
    let outcome = stream_utf8_chunks(stream, signals, true, |chunk| acc.push_chunk(chunk, span))?;

    match outcome {
        Utf8StreamOutcome::Valid => {
            Ok(acc.finish(span)?.into_pipeline_data_with_metadata(metadata))
        }
        Utf8StreamOutcome::TypeMismatchBinary => Ok(binary_type_error(span, stream_span, metadata)),
        Utf8StreamOutcome::InvalidTaggedString(failure) => {
            Err(failure.into_shell_error(stream_span))
        }
        Utf8StreamOutcome::ConsumerError(err) => Err(err),
    }
}

fn counter(contents: &str, span: Span) -> Value {
    let mut acc = StatsAccumulator::new();
    match acc
        .push_chunk(contents, span)
        .and_then(|()| acc.finish(span))
    {
        Ok(val) => val,
        Err(err) => Value::error(err, span),
    }
}

fn overflow_err(span: Span) -> ShellError {
    ShellError::OperatorOverflow {
        msg: "string statistics count exceeds maximum int value".into(),
        span,
        help: None,
    }
}

fn checked_add_u64(target: &mut u64, delta: u64, span: Span) -> Result<(), ShellError> {
    *target = target
        .checked_add(delta)
        .ok_or_else(|| overflow_err(span))?;
    Ok(())
}

/// Threshold at which a single unbroken UAX #29 word segment is compacted to O(1) bytes.
const MAX_WORD_SEGMENT_BYTES: usize = 256;

fn word_bound_count_2(a: char, b: char) -> usize {
    let mut buf = [0u8; 8];
    let n1 = a.encode_utf8(&mut buf).len();
    let n2 = b.encode_utf8(&mut buf[n1..]).len();
    std::str::from_utf8(&buf[..n1 + n2]).map_or(2, |s| s.split_word_bounds().count())
}

fn word_bound_count_3(a: char, b: char, c: char) -> usize {
    let mut buf = [0u8; 12];
    let n1 = a.encode_utf8(&mut buf).len();
    let n2 = b.encode_utf8(&mut buf[n1..]).len();
    let n3 = c.encode_utf8(&mut buf[n1 + n2..]).len();
    std::str::from_utf8(&buf[..n1 + n2 + n3]).map_or(3, |s| s.split_word_bounds().count())
}

fn is_word_ignorable(ch: char) -> bool {
    !ch.is_ascii() && word_bound_count_2('!', ch) == 1
}

fn is_single_char_word(ch: char) -> bool {
    let mut buf = [0u8; 4];
    let s = ch.encode_utf8(&mut buf);
    s.unicode_words().next().is_some()
}

fn is_word_emoji(ch: char) -> bool {
    // For any non-ignorable scalar `ch`, U+200D + `ch` stays one word-bound segment
    // iff WB3c matches (`ch` has `Extended_Pictographic`).
    word_bound_count_2('\u{200D}', ch) == 1
}

fn is_single_base_bridge_segment(seg: &str) -> bool {
    let mut chars = seg.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if is_word_ignorable(first) {
        return false;
    }
    // Only the WB6/WB7b/WB12 bridge categories (`MidLetter`, `MidNum`, `MidNumLet`,
    // `Single_Quote`, `Double_Quote`) can cause `UWordBounds::next()` to rewind across an
    // existing `seg0 | seg1` boundary when subsequent input arrives. Unlike `ALetter`,
    // `Hebrew_Letter`, `Numeric`, and `ExtendNumLet`, none of these joins directly after `'a'`
    // in a two-char string, yet each bridges `'a'`, `'א'`, or `'0'`.
    let is_bridge_punct = word_bound_count_2('a', first) != 1
        && (word_bound_count_3('a', first, 'a') == 1
            || word_bound_count_3('א', first, 'א') == 1
            || word_bound_count_3('0', first, '0') == 1);
    is_bridge_punct && chars.all(is_word_ignorable)
}

/// Compact a single unbroken UAX #29 word-boundary segment to <= 16 bytes while preserving
/// its word-ness (`unicode_words`), left-mergeability for single-base mid-word punctuation
/// segments, and exact right-edge boundary state (including WB7a `AcceptQLetter` and WB3c).
fn compact_single_word_segment(seg: &str, out: &mut String) {
    let has_word_char = seg.unicode_words().next().is_some();
    let ended_with_zwj = seg.ends_with('\u{200D}');

    let mut chars = seg.chars().rev();
    let mut last_base: Option<char> = None;
    let mut had_trailing_ignorable = false;
    let mut char_before_last: Option<char> = None;
    let mut prev_base: Option<char> = None;

    for ch in chars.by_ref() {
        if is_word_ignorable(ch) {
            had_trailing_ignorable = true;
        } else {
            last_base = Some(ch);
            break;
        }
    }

    if last_base.is_some()
        && let Some(before) = chars.next()
    {
        char_before_last = Some(before);
        if !is_word_ignorable(before) {
            prev_base = Some(before);
        } else {
            for ch in chars {
                if !is_word_ignorable(ch) {
                    prev_base = Some(ch);
                    break;
                }
            }
        }
    }

    let Some(last) = last_base else {
        // Segment consists solely of Extend/Format/ZWJ characters.
        if has_word_char {
            out.push('\u{0345}');
        } else if !ended_with_zwj {
            out.push('\u{0301}');
        }
        if ended_with_zwj {
            out.push('\u{200D}');
        }
        return;
    };

    // WB3c: ZWJ immediately before an Extended_Pictographic enters `Emoji` state, which
    // behaves like `FormatExtend(AcceptNone)` even if `last` is also ALetter (e.g. U+2139).
    if char_before_last == Some('\u{200D}') && is_word_emoji(last) {
        out.push('!');
        if has_word_char {
            out.push('\u{0345}');
        }
        if ended_with_zwj {
            out.push('\u{200D}');
        }
        return;
    }

    let last_is_word = is_single_char_word(last);

    if word_bound_count_2(last, '\'') == 1 {
        // WC_Hebrew_Letter (HLetter)
        if has_word_char && !last_is_word {
            out.push('א');
        } else {
            out.push(last);
        }
    } else if word_bound_count_2(last, 'a') == 1 {
        if word_bound_count_2(last, 'ア') == 1 {
            // WC_ExtendNumLet
            if has_word_char && !last_is_word {
                out.push('a');
            }
            out.push(last);
        } else if word_bound_count_3(last, ':', 'a') == 1 {
            // WC_ALetter (Letter)
            if has_word_char && !last_is_word {
                out.push('a');
            } else {
                out.push(last);
            }
        } else {
            // WC_Numeric (Numeric)
            if has_word_char && !last_is_word {
                out.push('0');
            } else {
                out.push(last);
            }
        }
    } else if word_bound_count_2(last, 'ア') == 1 {
        // WC_Katakana (Katakana)
        if has_word_char && !last_is_word {
            out.push('ア');
        } else {
            out.push(last);
        }
    } else if word_bound_count_2(last, '🇺') == 1 {
        // WC_Regional_Indicator: 1 RI => Regional(Half); >= 2 RIs => Regional(Full) (AcceptNone).
        if prev_base.is_some() {
            out.push('!');
            if has_word_char {
                out.push('\u{0345}');
            }
        } else {
            out.push(last);
            if has_word_char && !last_is_word {
                out.push('\u{0345}');
            }
        }
    } else if word_bound_count_2(last, ' ') == 1 {
        // WC_WSegSpace: WB3d applies only when no Extend/Format/ZWJ was skipped.
        if had_trailing_ignorable {
            out.push('!');
            if has_word_char {
                out.push('\u{0345}');
            }
        } else {
            out.push(last);
        }
    } else if word_bound_count_2('א', last) == 1 {
        // WC_Single_Quote:
        // - Preceded by another base char in the same unbroken segment => WB7a `AcceptQLetter`
        //   (Hebrew_Letter + Single_Quote), which still joins a following ALetter or Hebrew_Letter.
        // - Sole base char in segment (possible `seg1` after `seg0`) => keep `last` to preserve
        //   WB6/WB7/WB11/WB12 lookahead across `seg0 + seg1`.
        if let Some(prev) = prev_base {
            if has_word_char && !is_single_char_word(prev) {
                out.push('א');
            } else {
                out.push(prev);
            }
            out.push(last);
        } else {
            out.push(last);
            if has_word_char && !last_is_word {
                out.push('\u{0345}');
            }
        }
    } else if prev_base.is_none() {
        // Single-base non-word segment (e.g. `:`, `"`, `.`, `,` with trailing ignorables):
        // keep `last` so `(seg0, seg1)` preserves WB6/WB7b/WB12 lookahead.
        out.push(last);
        if has_word_char && !last_is_word {
            out.push('\u{0345}');
        }
    } else {
        // Multi-base segment ending in `AcceptNone`.
        out.push('!');
        if has_word_char {
            out.push('\u{0345}');
        }
    }

    if ended_with_zwj {
        out.push('\u{200D}');
    }
}

/// Bounded-memory, linear-time streaming UAX #29 word counter (`str::unicode_words().count()`).
///
/// Flushes in place after `\n` (WB3a). Within a single line, finalizes all segments except the
/// trailing 2 word-boundary segments (maximum UAX #29 lookahead across MidLetter/MidNum),
/// and compacts any single unbroken segment exceeding `MAX_WORD_SEGMENT_BYTES` down to <= 16 bytes.
struct WordCounter {
    count: u64,
    pending: String,
}

impl WordCounter {
    fn new() -> Self {
        Self {
            count: 0,
            pending: String::new(),
        }
    }

    fn is_pending_empty(&self) -> bool {
        self.pending.is_empty()
    }

    fn add_known(&mut self, delta: u64, span: Span) -> Result<(), ShellError> {
        checked_add_u64(&mut self.count, delta, span)
    }

    fn push(&mut self, chunk: &str, span: Span) -> Result<(), ShellError> {
        if chunk.is_empty() {
            return Ok(());
        }

        // Fast path: `\n` is an unconditional word boundary reset (WB3a).
        if let Some(last_nl) = chunk.as_bytes().iter().rposition(|&b| b == b'\n') {
            if self.pending.is_empty() {
                checked_add_u64(
                    &mut self.count,
                    chunk[..=last_nl].unicode_words().count() as u64,
                    span,
                )?;
            } else if let Some(first_nl) = chunk.as_bytes().iter().position(|&b| b == b'\n') {
                self.pending.push_str(&chunk[..=first_nl]);
                checked_add_u64(
                    &mut self.count,
                    self.pending.unicode_words().count() as u64,
                    span,
                )?;
                self.pending.clear();
                if last_nl > first_nl {
                    checked_add_u64(
                        &mut self.count,
                        chunk[first_nl + 1..=last_nl].unicode_words().count() as u64,
                        span,
                    )?;
                }
            }
            if last_nl + 1 < chunk.len() {
                self.pending.push_str(&chunk[last_nl + 1..]);
                self.reduce_pending(span)?;
            }
            return Ok(());
        }

        self.pending.push_str(chunk);
        self.reduce_pending(span)
    }

    fn reduce_pending(&mut self, span: Span) -> Result<(), ShellError> {
        // Walk word-bound segments, keeping the last two segments (which bound UAX #29 lookahead).
        let mut prev2: Option<(usize, &str)> = None;
        let mut prev1: Option<(usize, &str)> = None;
        let mut finalized_words: u64 = 0;

        for (idx, seg) in self.pending.split_word_bound_indices() {
            if let Some((_, finalized)) = prev2
                && finalized.unicode_words().next().is_some()
            {
                finalized_words = finalized_words
                    .checked_add(1)
                    .ok_or_else(|| overflow_err(span))?;
            }
            prev2 = prev1;
            prev1 = Some((idx, seg));
        }

        if let Some((seg0_start, seg0)) = prev2
            && let Some((seg1_start, seg1)) = prev1
        {
            if is_single_base_bridge_segment(seg1) {
                // `seg1` is a single mid-word bridge char (plus optional WB4 ignorables), so
                // future input may still merge `seg0 + seg1` via WB6/WB7/WB7b/WB11/WB12/WB3c.
                // Compaction preserves `seg0`'s right edge and `seg1`'s exact leading bridge char.
                checked_add_u64(&mut self.count, finalized_words, span)?;
                if seg0.len() > MAX_WORD_SEGMENT_BYTES || seg1.len() > MAX_WORD_SEGMENT_BYTES {
                    let mut compacted = String::with_capacity(32);
                    if seg0.len() > MAX_WORD_SEGMENT_BYTES {
                        compact_single_word_segment(seg0, &mut compacted);
                    } else {
                        compacted.push_str(seg0);
                    }
                    if seg1.len() > MAX_WORD_SEGMENT_BYTES {
                        compact_single_word_segment(seg1, &mut compacted);
                    } else {
                        compacted.push_str(seg1);
                    }
                    self.pending = compacted;
                } else if seg0_start > 0 {
                    self.pending.drain(..seg0_start);
                }
            } else {
                // No future input can erase the `seg0 | seg1` boundary in `unicode-segmentation`,
                // so commit `seg0` immediately before retaining or compacting `seg1`.
                if seg0.unicode_words().next().is_some() {
                    finalized_words = finalized_words
                        .checked_add(1)
                        .ok_or_else(|| overflow_err(span))?;
                }
                checked_add_u64(&mut self.count, finalized_words, span)?;
                if seg1.len() > MAX_WORD_SEGMENT_BYTES {
                    let mut compacted = String::with_capacity(16);
                    compact_single_word_segment(seg1, &mut compacted);
                    self.pending = compacted;
                } else if seg1_start > 0 {
                    self.pending.drain(..seg1_start);
                }
            }
        } else if let Some((_, only_seg)) = prev1
            && only_seg.len() > MAX_WORD_SEGMENT_BYTES
        {
            let mut compacted = String::with_capacity(16);
            compact_single_word_segment(only_seg, &mut compacted);
            self.pending = compacted;
        }

        Ok(())
    }

    fn finish(mut self, span: Span) -> Result<u64, ShellError> {
        if !self.pending.is_empty() {
            checked_add_u64(
                &mut self.count,
                self.pending.unicode_words().count() as u64,
                span,
            )?;
            self.pending.clear();
        }
        Ok(self.count)
    }
}

/// Exact finite-state encoding of `unicode-width 0.2.2`'s right-to-left `WidthInfo` transducer
/// (non-CJK mode). Maintaining `widths[s]` = total width of the prefix processed so far when
/// scanned right-to-left starting from right-hand state `s` gives an exact, zero-heap-allocation
/// O(1)-memory, O(n)-time left-to-right streaming `UnicodeWidthStr::width` counter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WidthState(u16);

const LIGATURE_TRANSPARENT_MASK: u16 = 0b0010_0000_0000_0000;
const VS_FLAGS_MASK: u16 = 0b1100_0010_0000_0000;

impl WidthState {
    const DEFAULT: Self = Self(0);
    const LINE_FEED: Self = Self(0b0000_0000_0000_0001);
    const EMOJI_MODIFIER: Self = Self(0b0000_0000_0000_0010);
    const REGIONAL_INDICATOR: Self = Self(0b0000_0000_0000_0011);
    const SEVERAL_REGIONAL_INDICATOR: Self = Self(0b0000_0000_0000_0100);
    const EMOJI_PRESENTATION: Self = Self(0b0000_0000_0000_0101);
    const ZWJ_EMOJI_PRESENTATION: Self = Self(0b0001_0000_0000_0110);
    const VS16_ZWJ_EMOJI_PRESENTATION: Self = Self(0b1001_0000_0000_0110);
    const KEYCAP_ZWJ_EMOJI_PRESENTATION: Self = Self(0b0001_0000_0000_0111);
    const VS16_KEYCAP_ZWJ_EMOJI_PRESENTATION: Self = Self(0b1001_0000_0000_0111);
    const REGIONAL_INDICATOR_ZWJ_PRESENTATION: Self = Self(0b0000_0000_0000_1001);
    const EVEN_REGIONAL_INDICATOR_ZWJ_PRESENTATION: Self = Self(0b0000_0000_0000_1010);
    const ODD_REGIONAL_INDICATOR_ZWJ_PRESENTATION: Self = Self(0b0000_0000_0000_1011);
    const TAG_END_ZWJ_EMOJI_PRESENTATION: Self = Self(0b0000_0000_0001_0000);
    const TAG_D1_END_ZWJ_EMOJI_PRESENTATION: Self = Self(0b0000_0000_0001_0001);
    const TAG_D2_END_ZWJ_EMOJI_PRESENTATION: Self = Self(0b0000_0000_0001_0010);
    const TAG_D3_END_ZWJ_EMOJI_PRESENTATION: Self = Self(0b0000_0000_0001_0011);
    const TAG_A1_END_ZWJ_EMOJI_PRESENTATION: Self = Self(0b0000_0000_0001_1001);
    const TAG_A2_END_ZWJ_EMOJI_PRESENTATION: Self = Self(0b0000_0000_0001_1010);
    const TAG_A3_END_ZWJ_EMOJI_PRESENTATION: Self = Self(0b0000_0000_0001_1011);
    const TAG_A4_END_ZWJ_EMOJI_PRESENTATION: Self = Self(0b0000_0000_0001_1100);
    const TAG_A5_END_ZWJ_EMOJI_PRESENTATION: Self = Self(0b0000_0000_0001_1101);
    const TAG_A6_END_ZWJ_EMOJI_PRESENTATION: Self = Self(0b0000_0000_0001_1110);
    const KIRAT_RAI_VOWEL_SIGN_E: Self = Self(0b0000_0000_0010_0000);
    const KIRAT_RAI_VOWEL_SIGN_AI: Self = Self(0b0000_0000_0010_0001);
    const VARIATION_SELECTOR_1_2_OR_3: Self = Self(0b0000_0010_0000_0000);
    const VARIATION_SELECTOR_15: Self = Self(0b0100_0000_0000_0000);
    const VARIATION_SELECTOR_16: Self = Self(0b1000_0000_0000_0000);
    const JOINING_GROUP_ALEF: Self = Self(0b0011_0000_1111_1111);
    const HEBREW_LETTER_LAMED: Self = Self(0b0011_1000_0000_0000);
    const ZWJ_HEBREW_LETTER_LAMED: Self = Self(0b0011_1100_0000_0000);
    const BUGINESE_LETTER_YA: Self = Self(0b0011_1000_0000_0001);
    const ZWJ_BUGINESE_LETTER_YA: Self = Self(0b0011_1100_0000_0001);
    const BUGINESE_VOWEL_SIGN_I_ZWJ_LETTER_YA: Self = Self(0b0011_1100_0000_0010);
    const TIFINAGH_CONSONANT: Self = Self(0b0011_1000_0000_0011);
    const ZWJ_TIFINAGH_CONSONANT: Self = Self(0b0011_1100_0000_0011);
    const TIFINAGH_JOINER_CONSONANT: Self = Self(0b0011_1100_0000_0100);
    const LISU_TONE_LETTER_MYA_NA_JEU: Self = Self(0b0011_1100_0000_0101);
    const OLD_TURKIC_LETTER_ORKHON_I: Self = Self(0b0011_1000_0000_0110);
    const ZWJ_OLD_TURKIC_LETTER_ORKHON_I: Self = Self(0b0011_1100_0000_0110);
    const KHMER_COENG_ELIGIBLE_LETTER: Self = Self(0b0011_1100_0000_0111);

    #[inline]
    const fn is_ligature_transparent(self) -> bool {
        (self.0 & 0b0000_1000_0000_0000) == 0b0000_1000_0000_0000
    }

    #[inline]
    const fn set_zwj_bit(self) -> Self {
        Self(self.0 | 0b0000_0100_0000_0000)
    }

    #[inline]
    const fn is_emoji_presentation(self) -> bool {
        (self.0 & Self::VARIATION_SELECTOR_16.0) == Self::VARIATION_SELECTOR_16.0
    }

    #[inline]
    const fn is_zwj_emoji_presentation(self) -> bool {
        (self.0 & 0b1011_0000_0000_0000) == 0b1001_0000_0000_0000
    }

    #[inline]
    const fn set_emoji_presentation(self) -> Self {
        if (self.0 & LIGATURE_TRANSPARENT_MASK) == LIGATURE_TRANSPARENT_MASK
            || (self.0 & 0b1001_0000_0000_0000) == 0b0001_0000_0000_0000
        {
            // Mirrors `unicode-width 0.2.2` bit semantics verbatim.
            Self(self.0 | Self::VARIATION_SELECTOR_16.0)
        } else {
            Self::VARIATION_SELECTOR_16
        }
    }

    #[inline]
    const fn unset_emoji_presentation(self) -> Self {
        if (self.0 & LIGATURE_TRANSPARENT_MASK) == LIGATURE_TRANSPARENT_MASK {
            Self(self.0 & !Self::VARIATION_SELECTOR_16.0)
        } else {
            Self::DEFAULT
        }
    }

    #[inline]
    const fn is_text_presentation(self) -> bool {
        (self.0 & Self::VARIATION_SELECTOR_15.0) == Self::VARIATION_SELECTOR_15.0
    }

    #[inline]
    const fn set_text_presentation(self) -> Self {
        if (self.0 & LIGATURE_TRANSPARENT_MASK) == LIGATURE_TRANSPARENT_MASK {
            Self(self.0 | Self::VARIATION_SELECTOR_15.0)
        } else {
            Self::VARIATION_SELECTOR_15
        }
    }

    #[inline]
    const fn unset_text_presentation(self) -> Self {
        Self(self.0 & !Self::VARIATION_SELECTOR_15.0)
    }

    #[inline]
    const fn is_vs1_2_3(self) -> bool {
        (self.0 & Self::VARIATION_SELECTOR_1_2_OR_3.0) == Self::VARIATION_SELECTOR_1_2_OR_3.0
    }

    #[inline]
    const fn set_vs1_2_3(self) -> Self {
        if (self.0 & LIGATURE_TRANSPARENT_MASK) == LIGATURE_TRANSPARENT_MASK {
            Self(self.0 | Self::VARIATION_SELECTOR_1_2_OR_3.0)
        } else {
            Self::VARIATION_SELECTOR_1_2_OR_3
        }
    }

    #[inline]
    const fn unset_vs1_2_3(self) -> Self {
        Self(self.0 & !Self::VARIATION_SELECTOR_1_2_OR_3.0)
    }

    #[inline]
    const fn to_index(self) -> usize {
        if (self.0 & LIGATURE_TRANSPARENT_MASK) != 0 {
            let base_idx = match self.0 & !VS_FLAGS_MASK {
                0b0011_0000_1111_1111 => 0,  // JOINING_GROUP_ALEF
                0b0011_1000_0000_0000 => 1,  // HEBREW_LETTER_LAMED
                0b0011_1100_0000_0000 => 2,  // ZWJ_HEBREW_LETTER_LAMED
                0b0011_1000_0000_0001 => 3,  // BUGINESE_LETTER_YA
                0b0011_1100_0000_0001 => 4,  // ZWJ_BUGINESE_LETTER_YA
                0b0011_1100_0000_0010 => 5,  // BUGINESE_VOWEL_SIGN_I_ZWJ_LETTER_YA
                0b0011_1000_0000_0011 => 6,  // TIFINAGH_CONSONANT
                0b0011_1100_0000_0011 => 7,  // ZWJ_TIFINAGH_CONSONANT
                0b0011_1100_0000_0100 => 8,  // TIFINAGH_JOINER_CONSONANT
                0b0011_1100_0000_0101 => 9,  // LISU_TONE_LETTER_MYA_NA_JEU
                0b0011_1000_0000_0110 => 10, // OLD_TURKIC_LETTER_ORKHON_I
                0b0011_1100_0000_0110 => 11, // ZWJ_OLD_TURKIC_LETTER_ORKHON_I
                0b0011_1100_0000_0111 => 12, // KHMER_COENG_ELIGIBLE_LETTER
                _ => return 0,
            };
            let vs_idx = ((((self.0 >> 15) & 1) << 2)
                | (((self.0 >> 14) & 1) << 1)
                | ((self.0 >> 9) & 1)) as usize;
            return GROUP_A_COUNT + base_idx * 8 + vs_idx;
        }
        match self {
            Self::DEFAULT => 0,
            Self::LINE_FEED => 1,
            Self::EMOJI_MODIFIER => 2,
            Self::REGIONAL_INDICATOR => 3,
            Self::SEVERAL_REGIONAL_INDICATOR => 4,
            Self::EMOJI_PRESENTATION => 5,
            Self::ZWJ_EMOJI_PRESENTATION => 6,
            Self::VS16_ZWJ_EMOJI_PRESENTATION => 7,
            Self::KEYCAP_ZWJ_EMOJI_PRESENTATION => 8,
            Self::VS16_KEYCAP_ZWJ_EMOJI_PRESENTATION => 9,
            Self::REGIONAL_INDICATOR_ZWJ_PRESENTATION => 10,
            Self::EVEN_REGIONAL_INDICATOR_ZWJ_PRESENTATION => 11,
            Self::ODD_REGIONAL_INDICATOR_ZWJ_PRESENTATION => 12,
            Self::TAG_END_ZWJ_EMOJI_PRESENTATION => 13,
            Self::TAG_D1_END_ZWJ_EMOJI_PRESENTATION => 14,
            Self::TAG_D2_END_ZWJ_EMOJI_PRESENTATION => 15,
            Self::TAG_D3_END_ZWJ_EMOJI_PRESENTATION => 16,
            Self::TAG_A1_END_ZWJ_EMOJI_PRESENTATION => 17,
            Self::TAG_A2_END_ZWJ_EMOJI_PRESENTATION => 18,
            Self::TAG_A3_END_ZWJ_EMOJI_PRESENTATION => 19,
            Self::TAG_A4_END_ZWJ_EMOJI_PRESENTATION => 20,
            Self::TAG_A5_END_ZWJ_EMOJI_PRESENTATION => 21,
            Self::TAG_A6_END_ZWJ_EMOJI_PRESENTATION => 22,
            Self::KIRAT_RAI_VOWEL_SIGN_E => 23,
            Self::KIRAT_RAI_VOWEL_SIGN_AI => 24,
            Self::VARIATION_SELECTOR_1_2_OR_3 => 25,
            Self::VARIATION_SELECTOR_15 => 26,
            Self::VARIATION_SELECTOR_16 => 27,
            _ => 0,
        }
    }
}

const GROUP_A_COUNT: usize = 28;
const GROUP_B_BASES_COUNT: usize = 13;
const NUM_WIDTH_STATES: usize = GROUP_A_COUNT + GROUP_B_BASES_COUNT * 8;
const DEFAULT_WIDTH_STATE_IDX: usize = 0;
const LINE_FEED_WIDTH_STATE_IDX: usize = 1;

const GROUP_A_STATES: [WidthState; GROUP_A_COUNT] = [
    WidthState::DEFAULT,
    WidthState::LINE_FEED,
    WidthState::EMOJI_MODIFIER,
    WidthState::REGIONAL_INDICATOR,
    WidthState::SEVERAL_REGIONAL_INDICATOR,
    WidthState::EMOJI_PRESENTATION,
    WidthState::ZWJ_EMOJI_PRESENTATION,
    WidthState::VS16_ZWJ_EMOJI_PRESENTATION,
    WidthState::KEYCAP_ZWJ_EMOJI_PRESENTATION,
    WidthState::VS16_KEYCAP_ZWJ_EMOJI_PRESENTATION,
    WidthState::REGIONAL_INDICATOR_ZWJ_PRESENTATION,
    WidthState::EVEN_REGIONAL_INDICATOR_ZWJ_PRESENTATION,
    WidthState::ODD_REGIONAL_INDICATOR_ZWJ_PRESENTATION,
    WidthState::TAG_END_ZWJ_EMOJI_PRESENTATION,
    WidthState::TAG_D1_END_ZWJ_EMOJI_PRESENTATION,
    WidthState::TAG_D2_END_ZWJ_EMOJI_PRESENTATION,
    WidthState::TAG_D3_END_ZWJ_EMOJI_PRESENTATION,
    WidthState::TAG_A1_END_ZWJ_EMOJI_PRESENTATION,
    WidthState::TAG_A2_END_ZWJ_EMOJI_PRESENTATION,
    WidthState::TAG_A3_END_ZWJ_EMOJI_PRESENTATION,
    WidthState::TAG_A4_END_ZWJ_EMOJI_PRESENTATION,
    WidthState::TAG_A5_END_ZWJ_EMOJI_PRESENTATION,
    WidthState::TAG_A6_END_ZWJ_EMOJI_PRESENTATION,
    WidthState::KIRAT_RAI_VOWEL_SIGN_E,
    WidthState::KIRAT_RAI_VOWEL_SIGN_AI,
    WidthState::VARIATION_SELECTOR_1_2_OR_3,
    WidthState::VARIATION_SELECTOR_15,
    WidthState::VARIATION_SELECTOR_16,
];

const GROUP_B_BASES: [u16; GROUP_B_BASES_COUNT] = [
    WidthState::JOINING_GROUP_ALEF.0,
    WidthState::HEBREW_LETTER_LAMED.0,
    WidthState::ZWJ_HEBREW_LETTER_LAMED.0,
    WidthState::BUGINESE_LETTER_YA.0,
    WidthState::ZWJ_BUGINESE_LETTER_YA.0,
    WidthState::BUGINESE_VOWEL_SIGN_I_ZWJ_LETTER_YA.0,
    WidthState::TIFINAGH_CONSONANT.0,
    WidthState::ZWJ_TIFINAGH_CONSONANT.0,
    WidthState::TIFINAGH_JOINER_CONSONANT.0,
    WidthState::LISU_TONE_LETTER_MYA_NA_JEU.0,
    WidthState::OLD_TURKIC_LETTER_ORKHON_I.0,
    WidthState::ZWJ_OLD_TURKIC_LETTER_ORKHON_I.0,
    WidthState::KHMER_COENG_ELIGIBLE_LETTER.0,
];

const ALL_WIDTH_STATES: [WidthState; NUM_WIDTH_STATES] = {
    let mut states = [WidthState::DEFAULT; NUM_WIDTH_STATES];
    let mut i = 0;
    while i < GROUP_A_COUNT {
        states[i] = GROUP_A_STATES[i];
        i += 1;
    }
    let mut b = 0;
    while b < GROUP_B_BASES_COUNT {
        let mut vs: u16 = 0;
        while vs < 8 {
            let mut raw = GROUP_B_BASES[b];
            if (vs & 4) != 0 {
                raw |= WidthState::VARIATION_SELECTOR_16.0;
            }
            if (vs & 2) != 0 {
                raw |= WidthState::VARIATION_SELECTOR_15.0;
            }
            if (vs & 1) != 0 {
                raw |= WidthState::VARIATION_SELECTOR_1_2_OR_3.0;
            }
            states[GROUP_A_COUNT + b * 8 + vs as usize] = WidthState(raw);
            vs += 1;
        }
        b += 1;
    }
    states
};

#[inline]
fn probe_width_with_suffix(c: char, suffix: &str) -> usize {
    let mut buf = [0u8; 16];
    let n = c.encode_utf8(&mut buf).len();
    let s_bytes = suffix.as_bytes();
    if n + s_bytes.len() > buf.len() {
        return 0;
    }
    buf[n..n + s_bytes.len()].copy_from_slice(s_bytes);
    std::str::from_utf8(&buf[..n + s_bytes.len()]).map_or(0, UnicodeWidthStr::width)
}

#[inline]
fn probe_width_with_prefix(prefix: &str, c: char) -> usize {
    let mut buf = [0u8; 16];
    let p_bytes = prefix.as_bytes();
    if p_bytes.len() + 4 > buf.len() {
        return 0;
    }
    buf[..p_bytes.len()].copy_from_slice(p_bytes);
    let n = c.encode_utf8(&mut buf[p_bytes.len()..]).len();
    std::str::from_utf8(&buf[..p_bytes.len() + n]).map_or(0, UnicodeWidthStr::width)
}

#[inline]
fn probe_width_between(prefix: &str, c: char, suffix: &str) -> usize {
    let mut buf = [0u8; 16];
    let p_bytes = prefix.as_bytes();
    let s_bytes = suffix.as_bytes();
    if p_bytes.len() + 4 + s_bytes.len() > buf.len() {
        return 0;
    }
    buf[..p_bytes.len()].copy_from_slice(p_bytes);
    let n = c.encode_utf8(&mut buf[p_bytes.len()..]).len();
    let mid = p_bytes.len() + n;
    buf[mid..mid + s_bytes.len()].copy_from_slice(s_bytes);
    std::str::from_utf8(&buf[..mid + s_bytes.len()]).map_or(0, UnicodeWidthStr::width)
}

#[inline]
fn is_width_ligature_transparent(c: char) -> bool {
    matches!(
        c,
        '\u{034F}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180D}'
            | '\u{180F}'
            | '\u{200D}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

/// Exact per-character properties queried from `unicode-width`'s public API (zero duplicated tables).
struct WidthCharProps {
    base_width: u8,
    base_state: WidthState,
    starts_emoji_pres: bool,
    starts_text_pres: bool,
    is_emoji_mod_base: bool,
    is_transparent_zw: bool,
    is_lig_trans: bool,
    is_full_reset: bool,
}

impl WidthCharProps {
    #[inline]
    fn of_non_ascii(c: char) -> Self {
        let base_width = c.width().unwrap_or(1) as u8;

        let base_state = match c {
            '\u{05DC}' => WidthState::HEBREW_LETTER_LAMED,
            '\u{0622}'..='\u{0882}' if base_width == 1 => {
                if probe_width_with_prefix("ل", c) == 1 {
                    WidthState::JOINING_GROUP_ALEF
                } else {
                    WidthState::DEFAULT
                }
            }
            '\u{1780}'..='\u{17AF}' if base_width == 1 => {
                if probe_width_with_prefix("\u{17D2}", c) == 0 {
                    WidthState::KHMER_COENG_ELIGIBLE_LETTER
                } else {
                    WidthState::DEFAULT
                }
            }
            '\u{1A10}' => WidthState::BUGINESE_LETTER_YA,
            '\u{2D31}'..='\u{2D6F}' if base_width == 1 => {
                if probe_width_with_prefix("\u{2D31}\u{200D}", c) == 1 {
                    WidthState::TIFINAGH_CONSONANT
                } else {
                    WidthState::DEFAULT
                }
            }
            '\u{A4FC}'..='\u{A4FD}' => WidthState::LISU_TONE_LETTER_MYA_NA_JEU,
            '\u{FE01}' => WidthState::VARIATION_SELECTOR_1_2_OR_3,
            '\u{FE0E}' => WidthState::VARIATION_SELECTOR_15,
            '\u{FE0F}' => WidthState::VARIATION_SELECTOR_16,
            '\u{10C03}' => WidthState::OLD_TURKIC_LETTER_ORKHON_I,
            '\u{16D67}' => WidthState::KIRAT_RAI_VOWEL_SIGN_E,
            '\u{16D68}' => WidthState::KIRAT_RAI_VOWEL_SIGN_AI,
            '\u{1F1E6}'..='\u{1F1FF}' => WidthState::REGIONAL_INDICATOR,
            '\u{1F3FB}'..='\u{1F3FF}' => WidthState::EMOJI_MODIFIER,
            _ if base_width == 2 => {
                if probe_width_with_prefix("👨\u{200D}", c) == 2 {
                    WidthState::EMOJI_PRESENTATION
                } else {
                    WidthState::DEFAULT
                }
            }
            _ => WidthState::DEFAULT,
        };

        let starts_emoji_pres = !matches!(c, '\u{FE0F}' | '\u{FE0E}' | '\u{FE01}')
            && probe_width_with_suffix(c, "\u{FE0F}") == 2
            && probe_width_with_suffix(c, "\u{FE0F}\u{200D}👨") == 2;

        let starts_text_pres = base_width == 2 && probe_width_with_suffix(c, "\u{FE0E}") == 1;

        let is_emoji_mod_base = base_width > 0 && probe_width_with_suffix(c, "\u{1F3FB}") == 2;

        let is_transparent_zw = base_width == 0
            && !matches!(c, '\u{FE0F}' | '\u{FE0E}' | '\u{FE01}')
            && probe_width_between("ل", c, "ا") == 1;

        let is_lig_trans = is_width_ligature_transparent(c);

        let is_special_literal = matches!(
            c,
            '\u{FE0F}'
                | '\u{FE01}'
                | '\u{FE0E}'
                | '\u{200D}'
                | '\u{2018}'
                | '\u{2019}'
                | '\u{201C}'
                | '\u{201D}'
                | '\u{0644}'
                | '\u{06B5}'..='\u{06B8}'
                | '\u{076A}'
                | '\u{08A6}'
                | '\u{08C7}'
                | '\u{05D0}'
                | '\u{17D2}'
                | '\u{1A17}'
                | '\u{1A15}'
                | '\u{2D7F}'
                | '\u{2D31}'..='\u{2D65}'
                | '\u{2D6F}'
                | '\u{A4F8}'..='\u{A4FB}'
                | '\u{10C32}'
                | '\u{1F1E6}'..='\u{1F1FF}'
                | '\u{20E3}'
                | '\u{1F3FB}'..='\u{1F3FF}'
                | '\u{E007F}'
                | '\u{E0061}'..='\u{E007A}'
                | '\u{E0030}'..='\u{E0039}'
                | '\u{1F3F4}'
                | '\u{16D63}'
                | '\u{16D67}'
                | '\u{16D68}'
                | '\u{16D69}'
        );

        let is_full_reset = base_state == WidthState::DEFAULT
            && !starts_emoji_pres
            && !starts_text_pres
            && !is_emoji_mod_base
            && !is_transparent_zw
            && !is_lig_trans
            && !is_special_literal;

        Self {
            base_width,
            base_state,
            starts_emoji_pres,
            starts_text_pres,
            is_emoji_mod_base,
            is_transparent_zw,
            is_lig_trans,
            is_full_reset,
        }
    }
}

/// Exact replica of `unicode-width 0.2.2`'s `width_in_str(c, next_info)` for `c > '\u{A0}'`.
#[inline]
fn width_step_non_ascii(
    c: char,
    props: &WidthCharProps,
    mut next_info: WidthState,
) -> (i8, WidthState) {
    if next_info.is_emoji_presentation() {
        if props.starts_emoji_pres {
            let width = if next_info.is_zwj_emoji_presentation() {
                0
            } else {
                2
            };
            return (width, WidthState::EMOJI_PRESENTATION);
        } else {
            next_info = next_info.unset_emoji_presentation();
        }
    }

    if next_info != WidthState::DEFAULT {
        if c == '\u{FE0F}' {
            return (0, next_info.set_emoji_presentation());
        }
        if c == '\u{FE01}' {
            return (0, next_info.set_vs1_2_3());
        }
        if c == '\u{FE0E}' {
            return (0, next_info.set_text_presentation());
        }
        if next_info.is_text_presentation() {
            if props.starts_text_pres {
                return (1, WidthState::DEFAULT);
            } else {
                next_info = next_info.unset_text_presentation();
            }
        } else if next_info.is_vs1_2_3() {
            if matches!(c, '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}') {
                return (2, WidthState::DEFAULT);
            } else {
                next_info = next_info.unset_vs1_2_3();
            }
        }
        if next_info.is_ligature_transparent() {
            if c == '\u{200D}' {
                return (0, next_info.set_zwj_bit());
            } else if props.is_lig_trans {
                return (0, next_info);
            }
        }

        match (next_info, c) {
            // Arabic Lam-Alef ligature
            (
                WidthState::JOINING_GROUP_ALEF,
                '\u{0644}' | '\u{06B5}'..='\u{06B8}' | '\u{076A}' | '\u{08A6}' | '\u{08C7}',
            ) => return (0, WidthState::DEFAULT),
            (WidthState::JOINING_GROUP_ALEF, _) if props.is_transparent_zw => {
                return (0, WidthState::JOINING_GROUP_ALEF);
            }

            // Hebrew Alef-ZWJ-Lamed ligature
            (WidthState::ZWJ_HEBREW_LETTER_LAMED, '\u{05D0}') => {
                return (0, WidthState::DEFAULT);
            }

            // Khmer coeng signs
            (WidthState::KHMER_COENG_ELIGIBLE_LETTER, '\u{17D2}') => {
                return (-1, WidthState::DEFAULT);
            }

            // Buginese <a, -i> ZWJ ya ligature
            (WidthState::ZWJ_BUGINESE_LETTER_YA, '\u{1A17}') => {
                return (0, WidthState::BUGINESE_VOWEL_SIGN_I_ZWJ_LETTER_YA);
            }
            (WidthState::BUGINESE_VOWEL_SIGN_I_ZWJ_LETTER_YA, '\u{1A15}') => {
                return (0, WidthState::DEFAULT);
            }

            // Tifinagh bi-consonants
            (WidthState::TIFINAGH_CONSONANT | WidthState::ZWJ_TIFINAGH_CONSONANT, '\u{2D7F}') => {
                return (1, WidthState::TIFINAGH_JOINER_CONSONANT);
            }
            (WidthState::ZWJ_TIFINAGH_CONSONANT, '\u{2D31}'..='\u{2D65}' | '\u{2D6F}') => {
                return (0, WidthState::DEFAULT);
            }
            (WidthState::TIFINAGH_JOINER_CONSONANT, '\u{2D31}'..='\u{2D65}' | '\u{2D6F}') => {
                return (-1, WidthState::DEFAULT);
            }

            // Lisu tone letter combinations
            (WidthState::LISU_TONE_LETTER_MYA_NA_JEU, '\u{A4F8}'..='\u{A4FB}') => {
                return (0, WidthState::DEFAULT);
            }

            // Old Turkic ligature
            (WidthState::ZWJ_OLD_TURKIC_LETTER_ORKHON_I, '\u{10C32}') => {
                return (0, WidthState::DEFAULT);
            }

            // Emoji modifier
            (WidthState::EMOJI_MODIFIER, _) if props.is_emoji_mod_base => {
                return (0, WidthState::EMOJI_PRESENTATION);
            }

            // Regional indicator
            (
                WidthState::REGIONAL_INDICATOR | WidthState::SEVERAL_REGIONAL_INDICATOR,
                '\u{1F1E6}'..='\u{1F1FF}',
            ) => return (1, WidthState::SEVERAL_REGIONAL_INDICATOR),

            // ZWJ emoji
            (
                WidthState::EMOJI_PRESENTATION
                | WidthState::SEVERAL_REGIONAL_INDICATOR
                | WidthState::EVEN_REGIONAL_INDICATOR_ZWJ_PRESENTATION
                | WidthState::ODD_REGIONAL_INDICATOR_ZWJ_PRESENTATION
                | WidthState::EMOJI_MODIFIER,
                '\u{200D}',
            ) => return (0, WidthState::ZWJ_EMOJI_PRESENTATION),
            (WidthState::ZWJ_EMOJI_PRESENTATION, '\u{20E3}') => {
                return (0, WidthState::KEYCAP_ZWJ_EMOJI_PRESENTATION);
            }
            (WidthState::VS16_ZWJ_EMOJI_PRESENTATION, _) if props.starts_emoji_pres => {
                return (0, WidthState::EMOJI_PRESENTATION);
            }
            (WidthState::ZWJ_EMOJI_PRESENTATION, '\u{1F1E6}'..='\u{1F1FF}') => {
                return (1, WidthState::REGIONAL_INDICATOR_ZWJ_PRESENTATION);
            }
            (
                WidthState::REGIONAL_INDICATOR_ZWJ_PRESENTATION
                | WidthState::ODD_REGIONAL_INDICATOR_ZWJ_PRESENTATION,
                '\u{1F1E6}'..='\u{1F1FF}',
            ) => return (-1, WidthState::EVEN_REGIONAL_INDICATOR_ZWJ_PRESENTATION),
            (WidthState::EVEN_REGIONAL_INDICATOR_ZWJ_PRESENTATION, '\u{1F1E6}'..='\u{1F1FF}') => {
                return (3, WidthState::ODD_REGIONAL_INDICATOR_ZWJ_PRESENTATION);
            }
            (WidthState::ZWJ_EMOJI_PRESENTATION, '\u{1F3FB}'..='\u{1F3FF}') => {
                return (0, WidthState::EMOJI_MODIFIER);
            }
            (WidthState::ZWJ_EMOJI_PRESENTATION, '\u{E007F}') => {
                return (0, WidthState::TAG_END_ZWJ_EMOJI_PRESENTATION);
            }
            (WidthState::TAG_END_ZWJ_EMOJI_PRESENTATION, '\u{E0061}'..='\u{E007A}') => {
                return (0, WidthState::TAG_A1_END_ZWJ_EMOJI_PRESENTATION);
            }
            (WidthState::TAG_A1_END_ZWJ_EMOJI_PRESENTATION, '\u{E0061}'..='\u{E007A}') => {
                return (0, WidthState::TAG_A2_END_ZWJ_EMOJI_PRESENTATION);
            }
            (WidthState::TAG_A2_END_ZWJ_EMOJI_PRESENTATION, '\u{E0061}'..='\u{E007A}') => {
                return (0, WidthState::TAG_A3_END_ZWJ_EMOJI_PRESENTATION);
            }
            (WidthState::TAG_A3_END_ZWJ_EMOJI_PRESENTATION, '\u{E0061}'..='\u{E007A}') => {
                return (0, WidthState::TAG_A4_END_ZWJ_EMOJI_PRESENTATION);
            }
            (WidthState::TAG_A4_END_ZWJ_EMOJI_PRESENTATION, '\u{E0061}'..='\u{E007A}') => {
                return (0, WidthState::TAG_A5_END_ZWJ_EMOJI_PRESENTATION);
            }
            (WidthState::TAG_A5_END_ZWJ_EMOJI_PRESENTATION, '\u{E0061}'..='\u{E007A}') => {
                return (0, WidthState::TAG_A6_END_ZWJ_EMOJI_PRESENTATION);
            }
            (
                WidthState::TAG_END_ZWJ_EMOJI_PRESENTATION
                | WidthState::TAG_A1_END_ZWJ_EMOJI_PRESENTATION
                | WidthState::TAG_A2_END_ZWJ_EMOJI_PRESENTATION
                | WidthState::TAG_A3_END_ZWJ_EMOJI_PRESENTATION
                | WidthState::TAG_A4_END_ZWJ_EMOJI_PRESENTATION,
                '\u{E0030}'..='\u{E0039}',
            ) => return (0, WidthState::TAG_D1_END_ZWJ_EMOJI_PRESENTATION),
            (WidthState::TAG_D1_END_ZWJ_EMOJI_PRESENTATION, '\u{E0030}'..='\u{E0039}') => {
                return (0, WidthState::TAG_D2_END_ZWJ_EMOJI_PRESENTATION);
            }
            (WidthState::TAG_D2_END_ZWJ_EMOJI_PRESENTATION, '\u{E0030}'..='\u{E0039}') => {
                return (0, WidthState::TAG_D3_END_ZWJ_EMOJI_PRESENTATION);
            }
            (
                WidthState::TAG_A3_END_ZWJ_EMOJI_PRESENTATION
                | WidthState::TAG_A4_END_ZWJ_EMOJI_PRESENTATION
                | WidthState::TAG_A5_END_ZWJ_EMOJI_PRESENTATION
                | WidthState::TAG_A6_END_ZWJ_EMOJI_PRESENTATION
                | WidthState::TAG_D3_END_ZWJ_EMOJI_PRESENTATION,
                '\u{1F3F4}',
            ) => return (0, WidthState::EMOJI_PRESENTATION),
            (WidthState::ZWJ_EMOJI_PRESENTATION, _)
                if props.base_state == WidthState::EMOJI_PRESENTATION =>
            {
                return (0, WidthState::EMOJI_PRESENTATION);
            }

            // Kirat Rai
            (WidthState::KIRAT_RAI_VOWEL_SIGN_E, '\u{16D63}') => {
                return (0, WidthState::DEFAULT);
            }
            (WidthState::KIRAT_RAI_VOWEL_SIGN_E, '\u{16D67}') => {
                return (0, WidthState::KIRAT_RAI_VOWEL_SIGN_AI);
            }
            (WidthState::KIRAT_RAI_VOWEL_SIGN_E, '\u{16D68}') => {
                return (1, WidthState::KIRAT_RAI_VOWEL_SIGN_E);
            }
            (WidthState::KIRAT_RAI_VOWEL_SIGN_E, '\u{16D69}') => {
                return (0, WidthState::DEFAULT);
            }
            (WidthState::KIRAT_RAI_VOWEL_SIGN_AI, '\u{16D63}') => {
                return (0, WidthState::DEFAULT);
            }

            _ => {}
        }
    }

    (props.base_width as i8, props.base_state)
}

/// Returns true iff ASCII byte `b` ignores all incoming right-hand `WidthState`s,
/// collapsing the prefix width vector to a single uniform value immediately after `b`.
#[inline]
fn is_ascii_width_reset(b: u8) -> bool {
    b < 0x80 && b != b'\r' && !matches!(b, b'0'..=b'9' | b'#' | b'*')
}

fn count_ascii_width(bytes: &[u8]) -> u64 {
    let mut crlf: u64 = 0;
    let mut prev_cr = false;
    for &b in bytes {
        if b == b'\n' && prev_cr {
            crlf += 1;
        }
        prev_cr = b == b'\r';
    }
    bytes.len() as u64 - crlf
}

/// Strictly O(1)-memory (zero heap allocation), O(n)-time exact streaming `UnicodeWidthStr::width`
/// counter matching `unicode-width 0.2.2` across arbitrary chunk boundaries.
struct WidthCounter {
    /// `widths[s]` = exact width of the processed prefix if scanned right-to-left starting from
    /// right-hand state `ALL_WIDTH_STATES[s]`. When `is_uniform` is true, every entry logically
    /// equals `widths[DEFAULT_WIDTH_STATE_IDX]`.
    widths: [i128; NUM_WIDTH_STATES],
    is_uniform: bool,
}

impl WidthCounter {
    fn new() -> Self {
        Self {
            widths: [0; NUM_WIDTH_STATES],
            is_uniform: true,
        }
    }

    #[inline]
    fn is_uniform(&self) -> bool {
        self.is_uniform
    }

    #[inline]
    fn get_state_width(&self, idx: usize) -> i128 {
        if self.is_uniform {
            self.widths[DEFAULT_WIDTH_STATE_IDX]
        } else {
            self.widths[idx]
        }
    }

    fn add_known(&mut self, delta: u64, span: Span) -> Result<(), ShellError> {
        let next = self.widths[DEFAULT_WIDTH_STATE_IDX] + i128::from(delta);
        if next > u64::MAX as i128 {
            return Err(overflow_err(span));
        }
        self.widths[DEFAULT_WIDTH_STATE_IDX] = next;
        self.is_uniform = true;
        Ok(())
    }

    fn push(&mut self, chunk: &str, span: Span) -> Result<(), ShellError> {
        if chunk.is_empty() {
            return Ok(());
        }

        let bytes = chunk.as_bytes();
        // Fast path: split at ASCII reset bytes (such as spaces, ASCII letters, or `\n`),
        // delegating any reset-terminated interior directly to `UnicodeWidthStr::width` (or
        // `count_ascii_width` for pure ASCII) while feeding only the boundary prefix/suffix
        // into the exact finite-state transducer.
        if let Some(last_reset) = bytes.iter().rposition(|&b| is_ascii_width_reset(b)) {
            let last_reset_end = last_reset + 1;
            if self.is_uniform {
                let prefix = &chunk[..last_reset_end];
                let w = if prefix.is_ascii() {
                    count_ascii_width(prefix.as_bytes())
                } else {
                    UnicodeWidthStr::width(prefix) as u64
                };
                self.add_known(w, span)?;
            } else if let Some(first_reset) = bytes.iter().position(|&b| is_ascii_width_reset(b)) {
                let first_reset_end = first_reset + 1;
                for ch in chunk[..first_reset_end].chars() {
                    self.step_char(ch, span)?;
                }
                if last_reset_end > first_reset_end {
                    let mid = &chunk[first_reset_end..last_reset_end];
                    let w = if mid.is_ascii() {
                        count_ascii_width(mid.as_bytes())
                    } else {
                        UnicodeWidthStr::width(mid) as u64
                    };
                    self.add_known(w, span)?;
                }
            }
            for ch in chunk[last_reset_end..].chars() {
                self.step_char(ch, span)?;
            }
            return Ok(());
        }

        for ch in chunk.chars() {
            self.step_char(ch, span)?;
        }
        Ok(())
    }

    fn step_char(&mut self, c: char, span: Span) -> Result<(), ShellError> {
        if c <= '\u{A0}' {
            match c {
                '\n' => {
                    let next = self.get_state_width(LINE_FEED_WIDTH_STATE_IDX) + 1;
                    if next > u64::MAX as i128 {
                        return Err(overflow_err(span));
                    }
                    self.widths[DEFAULT_WIDTH_STATE_IDX] = next;
                    self.is_uniform = true;
                }
                '\r' => {
                    let d = self.widths[DEFAULT_WIDTH_STATE_IDX];
                    let next = d + 1;
                    if next > u64::MAX as i128 {
                        return Err(overflow_err(span));
                    }
                    self.widths.fill(next);
                    self.widths[LINE_FEED_WIDTH_STATE_IDX] = d;
                    self.is_uniform = false;
                }
                '0'..='9' | '#' | '*' => {
                    let d = self.widths[DEFAULT_WIDTH_STATE_IDX];
                    let ep = self.get_state_width(WidthState::EMOJI_PRESENTATION.to_index());
                    let next_default = d + 1;
                    if next_default > u64::MAX as i128 {
                        return Err(overflow_err(span));
                    }
                    let mut next = [next_default; NUM_WIDTH_STATES];
                    for (idx, &state) in ALL_WIDTH_STATES.iter().enumerate() {
                        if state.is_emoji_presentation() {
                            let add: i128 = if state.is_zwj_emoji_presentation() {
                                0
                            } else {
                                2
                            };
                            next[idx] = ep + add;
                        }
                    }
                    self.widths = next;
                    self.is_uniform = false;
                }
                _ => {
                    let next = self.widths[DEFAULT_WIDTH_STATE_IDX] + 1;
                    if next > u64::MAX as i128 {
                        return Err(overflow_err(span));
                    }
                    self.widths[DEFAULT_WIDTH_STATE_IDX] = next;
                    self.is_uniform = true;
                }
            }
            return Ok(());
        }

        let props = WidthCharProps::of_non_ascii(c);
        if props.is_full_reset {
            let next = self.widths[DEFAULT_WIDTH_STATE_IDX] + i128::from(props.base_width);
            if next > u64::MAX as i128 {
                return Err(overflow_err(span));
            }
            self.widths[DEFAULT_WIDTH_STATE_IDX] = next;
            self.is_uniform = true;
            return Ok(());
        }

        if self.is_uniform {
            let base = self.widths[DEFAULT_WIDTH_STATE_IDX];
            self.widths.fill(base);
            self.is_uniform = false;
        }

        let mut next = [0i128; NUM_WIDTH_STATES];
        for (idx, &state) in ALL_WIDTH_STATES.iter().enumerate() {
            let (add, prev_state) = width_step_non_ascii(c, &props, state);
            next[idx] = self.widths[prev_state.to_index()] + i128::from(add);
        }
        if next[DEFAULT_WIDTH_STATE_IDX] > u64::MAX as i128 {
            return Err(overflow_err(span));
        }
        self.widths = next;
        Ok(())
    }

    fn finish(self, span: Span) -> Result<u64, ShellError> {
        u64::try_from(self.widths[DEFAULT_WIDTH_STATE_IDX]).map_err(|_| overflow_err(span))
    }
}

/// Strictly bounded-memory, linear-time streaming accumulator for all six `str stats` counters
/// with exact Unicode parity across arbitrary chunk boundaries and checked arithmetic.
struct StatsAccumulator {
    bytes: u64,
    chars: u64,
    line_endings: u64,
    prev_was_cr: bool,
    ended_with_line_ending: bool,
    is_empty: bool,
    graphemes: GraphemeCounter,
    words: WordCounter,
    unicode_width: WidthCounter,
}

impl StatsAccumulator {
    fn new() -> Self {
        Self {
            bytes: 0,
            chars: 0,
            line_endings: 0,
            prev_was_cr: false,
            ended_with_line_ending: false,
            is_empty: true,
            graphemes: GraphemeCounter::new(),
            words: WordCounter::new(),
            unicode_width: WidthCounter::new(),
        }
    }

    fn push_chunk(&mut self, chunk: &str, span: Span) -> Result<(), ShellError> {
        if chunk.is_empty() {
            return Ok(());
        }

        // Fast path: pure ASCII line-terminated prefix when all sub-counters have no pending
        // non-ASCII state. Counts bytes, chars, lines, graphemes, and unicode-width in one pass.
        if chunk.is_ascii()
            && self.graphemes.is_ascii_clean()
            && self.words.is_pending_empty()
            && self.unicode_width.is_uniform()
            && let Some(last_nl) = chunk.as_bytes().iter().rposition(|&b| b == b'\n')
        {
            self.push_ascii_line_terminated(&chunk[..=last_nl], span)?;
            if last_nl + 1 < chunk.len() {
                self.push_general(&chunk[last_nl + 1..], span)?;
            }
            return Ok(());
        }

        self.push_general(chunk, span)
    }

    fn push_ascii_line_terminated(&mut self, seg: &str, span: Span) -> Result<(), ShellError> {
        let bytes = seg.as_bytes();
        let len = bytes.len() as u64;
        let mut crlf_count: u64 = 0;
        let mut line_endings: u64 = 0;
        let mut prev_was_cr = self.prev_was_cr;

        for &b in bytes {
            match b {
                b'\r' => {
                    line_endings += 1;
                    prev_was_cr = true;
                }
                b'\n' => {
                    if prev_was_cr {
                        crlf_count += 1;
                    } else {
                        line_endings += 1;
                    }
                    prev_was_cr = false;
                }
                b'\x0C' => {
                    line_endings += 1;
                    prev_was_cr = false;
                }
                _ => {
                    prev_was_cr = false;
                }
            }
        }

        self.is_empty = false;
        self.prev_was_cr = prev_was_cr;
        self.ended_with_line_ending = true;
        checked_add_u64(&mut self.bytes, len, span)?;
        checked_add_u64(&mut self.chars, len, span)?;
        checked_add_u64(&mut self.line_endings, line_endings, span)?;

        let non_crlf = len - crlf_count;
        self.graphemes.push_ascii_known(non_crlf, b'\n', span)?;
        self.unicode_width.add_known(non_crlf, span)?;
        self.words
            .add_known(seg.unicode_words().count() as u64, span)?;
        Ok(())
    }

    fn push_general(&mut self, chunk: &str, span: Span) -> Result<(), ShellError> {
        self.is_empty = false;
        checked_add_u64(&mut self.bytes, chunk.len() as u64, span)?;

        if chunk.is_ascii() {
            let bytes = chunk.as_bytes();
            let mut line_endings: u64 = 0;
            let mut prev_was_cr = self.prev_was_cr;
            for &b in bytes {
                match b {
                    b'\r' => {
                        line_endings += 1;
                        prev_was_cr = true;
                    }
                    b'\n' => {
                        if !prev_was_cr {
                            line_endings += 1;
                        }
                        prev_was_cr = false;
                    }
                    b'\x0C' => {
                        line_endings += 1;
                        prev_was_cr = false;
                    }
                    _ => {
                        prev_was_cr = false;
                    }
                }
            }
            self.prev_was_cr = prev_was_cr;
            self.ended_with_line_ending = matches!(bytes.last(), Some(b'\n' | b'\r' | b'\x0C'));
            checked_add_u64(&mut self.chars, bytes.len() as u64, span)?;
            checked_add_u64(&mut self.line_endings, line_endings, span)?;
        } else {
            let mut chars: u64 = 0;
            let mut line_endings: u64 = 0;
            let mut prev_was_cr = self.prev_was_cr;
            let mut ended_with_line_ending = false;
            for ch in chunk.chars() {
                chars += 1;
                match ch {
                    '\r' => {
                        line_endings += 1;
                        prev_was_cr = true;
                        ended_with_line_ending = true;
                    }
                    '\n' => {
                        if !prev_was_cr {
                            line_endings += 1;
                        }
                        prev_was_cr = false;
                        ended_with_line_ending = true;
                    }
                    '\u{0085}' | '\u{000C}' | '\u{2028}' | '\u{2029}' => {
                        line_endings += 1;
                        prev_was_cr = false;
                        ended_with_line_ending = true;
                    }
                    _ => {
                        prev_was_cr = false;
                        ended_with_line_ending = false;
                    }
                }
            }
            self.prev_was_cr = prev_was_cr;
            self.ended_with_line_ending = ended_with_line_ending;
            checked_add_u64(&mut self.chars, chars, span)?;
            checked_add_u64(&mut self.line_endings, line_endings, span)?;
        }

        self.graphemes.push(chunk, span)?;
        self.words.push(chunk, span)?;
        self.unicode_width.push(chunk, span)?;
        Ok(())
    }

    fn finish_counts(self, span: Span) -> Result<[u64; 6], ShellError> {
        let lines = if self.is_empty {
            0
        } else if self.ended_with_line_ending {
            self.line_endings
        } else {
            self.line_endings
                .checked_add(1)
                .ok_or_else(|| overflow_err(span))?
        };
        let words = self.words.finish(span)?;
        let unicode_width = self.unicode_width.finish(span)?;

        Ok([
            lines,
            words,
            self.bytes,
            self.chars,
            self.graphemes.count(),
            unicode_width,
        ])
    }

    fn finish(self, span: Span) -> Result<Value, ShellError> {
        let [lines, words, bytes, chars, graphemes, unicode_width] = self.finish_counts(span)?;
        let to_int = |n: u64| -> Result<Value, ShellError> {
            i64::try_from(n)
                .map(|v| Value::int(v, span))
                .map_err(|_| overflow_err(span))
        };

        let record = record! {
            "lines" => to_int(lines)?,
            "words" => to_int(words)?,
            "bytes" => to_int(bytes)?,
            "chars" => to_int(chars)?,
            "graphemes" => to_int(graphemes)?,
            "unicode-width" => to_int(unicode_width)?,
        };

        Ok(Value::record(record, span))
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::strings::str_::stream_utf8_reader;
    use nu_protocol::{ByteStream, ByteStreamType, DataSource, Signals};
    use std::collections::BTreeMap;
    use std::io::{self, Read};

    type Counted = BTreeMap<Counter, usize>;

    #[derive(Debug, Hash, PartialEq, Eq, PartialOrd, Ord, Copy, Clone)]
    enum Counter {
        Lines,
        Words,
        Bytes,
        GraphemeClusters,
        CodePoints,
        UnicodeWidth,
    }

    const ALL_COUNTERS: [Counter; 6] = [
        Counter::GraphemeClusters,
        Counter::Bytes,
        Counter::Lines,
        Counter::Words,
        Counter::CodePoints,
        Counter::UnicodeWidth,
    ];

    fn count_lines_ref(s: &str) -> usize {
        if s.is_empty() {
            return 0;
        }
        let mut line_endings = 0usize;
        let mut prev_was_cr = false;
        let mut ended_with_line_ending = false;
        for ch in s.chars() {
            match ch {
                '\r' => {
                    line_endings += 1;
                    prev_was_cr = true;
                    ended_with_line_ending = true;
                }
                '\n' => {
                    if !prev_was_cr {
                        line_endings += 1;
                    }
                    prev_was_cr = false;
                    ended_with_line_ending = true;
                }
                '\u{0085}' | '\u{000C}' | '\u{2028}' | '\u{2029}' => {
                    line_endings += 1;
                    prev_was_cr = false;
                    ended_with_line_ending = true;
                }
                _ => {
                    prev_was_cr = false;
                    ended_with_line_ending = false;
                }
            }
        }
        if ended_with_line_ending {
            line_endings
        } else {
            line_endings + 1
        }
    }

    fn reference_counts(s: &str) -> [u64; 6] {
        [
            count_lines_ref(s) as u64,
            s.unicode_words().count() as u64,
            s.len() as u64,
            s.chars().count() as u64,
            s.graphemes(true).count() as u64,
            UnicodeWidthStr::width(s) as u64,
        ]
    }

    fn uwc_count<'a, I>(counters: I, s: &str) -> Counted
    where
        I: IntoIterator<Item = &'a Counter>,
    {
        let mut acc = StatsAccumulator::new();
        acc.push_chunk(s, Span::test_data()).unwrap();
        let [lines, words, bytes, chars, graphemes, unicode_width] =
            acc.finish_counts(Span::test_data()).unwrap();
        counters
            .into_iter()
            .map(|c| {
                let val = match c {
                    Counter::Lines => lines as usize,
                    Counter::Words => words as usize,
                    Counter::Bytes => bytes as usize,
                    Counter::CodePoints => chars as usize,
                    Counter::GraphemeClusters => graphemes as usize,
                    Counter::UnicodeWidth => unicode_width as usize,
                };
                (*c, val)
            })
            .collect()
    }

    struct ChunkedReader<'a> {
        data: &'a [u8],
        chunk_size: usize,
    }

    impl Read for ChunkedReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.data.is_empty() {
                return Ok(0);
            }
            let n = buf.len().min(self.chunk_size).min(self.data.len());
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(StrStats)
    }

    #[test]
    fn test_one_newline() {
        let s = "\n".to_string();
        let counts = uwc_count(&ALL_COUNTERS[..], &s);
        let mut correct_counts = BTreeMap::new();
        correct_counts.insert(Counter::Lines, 1);
        correct_counts.insert(Counter::Words, 0);
        correct_counts.insert(Counter::GraphemeClusters, 1);
        correct_counts.insert(Counter::Bytes, 1);
        correct_counts.insert(Counter::CodePoints, 1);
        correct_counts.insert(Counter::UnicodeWidth, 1);

        assert_eq!(correct_counts, counts);
    }

    #[test]
    fn test_count_counts_lines() {
        const NEL: &str = "\u{0085}"; // 0x00c285
        const FF: &str = "\u{000C}"; // 0x00000c
        const LS: &str = "\u{2028}"; // 0xe280a8
        const PS: &str = "\u{2029}"; // 0xe280a9

        let mut s = String::from("foo\r\nbar\n\nbaz");
        s += NEL;
        s += "quux";
        s += FF;
        s += LS;
        s += "xi";
        s += PS;
        s += "\n";

        let counts = uwc_count(&ALL_COUNTERS[..], &s);

        let mut correct_counts = BTreeMap::new();
        correct_counts.insert(Counter::Lines, 8);
        correct_counts.insert(Counter::Words, 5);
        correct_counts.insert(Counter::GraphemeClusters, 23);
        correct_counts.insert(Counter::Bytes, 29);

        // one more than grapheme clusters because of \r\n
        correct_counts.insert(Counter::CodePoints, 24);
        correct_counts.insert(Counter::UnicodeWidth, 23);

        assert_eq!(correct_counts, counts);
    }

    #[test]
    fn test_count_counts_words() {
        let i_can_eat_glass = "Μπορῶ νὰ φάω σπασμένα γυαλιὰ χωρὶς νὰ πάθω τίποτα.";
        let s = String::from(i_can_eat_glass);

        let counts = uwc_count(&ALL_COUNTERS[..], &s);

        let mut correct_counts = BTreeMap::new();
        correct_counts.insert(Counter::GraphemeClusters, 50);
        correct_counts.insert(Counter::Lines, 1);
        correct_counts.insert(Counter::Bytes, i_can_eat_glass.len());
        correct_counts.insert(Counter::Words, 9);
        correct_counts.insert(Counter::CodePoints, 50);
        correct_counts.insert(Counter::UnicodeWidth, 50);

        assert_eq!(correct_counts, counts);
    }

    #[test]
    fn test_count_counts_codepoints() {
        let one = "é";
        let two = "é";

        let counters = [Counter::CodePoints];

        let counts = uwc_count(&counters[..], one);

        let mut correct_counts = BTreeMap::new();
        correct_counts.insert(Counter::CodePoints, 1);

        assert_eq!(correct_counts, counts);

        let counts = uwc_count(&counters[..], two);

        let mut correct_counts = BTreeMap::new();
        correct_counts.insert(Counter::CodePoints, 2);

        assert_eq!(correct_counts, counts);
    }

    #[test]
    fn width_state_index_bijection_and_transition_closure() {
        for (idx, &state) in ALL_WIDTH_STATES.iter().enumerate() {
            assert_eq!(
                state.to_index(),
                idx,
                "state {state:?} did not round-trip to index {idx}"
            );
        }

        let probe_chars = [
            '\n',
            '\r',
            'a',
            '0',
            '#',
            '*',
            '\u{00A9}',
            '\u{0301}',
            '\u{034F}',
            '\u{05D0}',
            '\u{05DC}',
            '\u{0627}',
            '\u{0644}',
            '\u{1780}',
            '\u{17D2}',
            '\u{1A10}',
            '\u{1A15}',
            '\u{1A17}',
            '\u{200C}',
            '\u{200D}',
            '\u{2018}',
            '\u{20E3}',
            '\u{2D31}',
            '\u{2D7F}',
            '\u{A4F8}',
            '\u{A4FC}',
            '\u{FE01}',
            '\u{FE0E}',
            '\u{FE0F}',
            '\u{10C03}',
            '\u{10C32}',
            '\u{16D63}',
            '\u{16D67}',
            '\u{16D68}',
            '\u{16D69}',
            '\u{1F1E6}',
            '\u{1F3F4}',
            '\u{1F3FB}',
            '\u{1F468}',
            '\u{E0031}',
            '\u{E0067}',
            '\u{E007F}',
            '中',
        ];
        for c in probe_chars {
            if c <= '\u{A0}' {
                continue;
            }
            let props = WidthCharProps::of_non_ascii(c);
            for &state in &ALL_WIDTH_STATES {
                let (_, next) = width_step_non_ascii(c, &props, state);
                assert_eq!(
                    ALL_WIDTH_STATES[next.to_index()],
                    next,
                    "unindexed transition output {next:?} for char {c:?} from {state:?}"
                );
            }
        }
    }

    #[test]
    fn width_counter_props_match_unicode_width_for_all_scalars() {
        for c in '\u{0000}'..='\u{00A0}' {
            for suffix in [
                "",
                "\n",
                "\r\n",
                "\u{FE0F}",
                "\u{FE0F}\u{20E3}",
                "\u{FE0F}\u{200D}👨",
                "\u{FE0F}\u{20E3}\u{200D}👨",
                "\u{FE0E}",
                "\u{0627}",
            ] {
                let s = format!("{c}{suffix}");
                let expected = UnicodeWidthStr::width(s.as_str()) as u64;
                let mut wc = WidthCounter::new();
                for ch in s.chars() {
                    let mut b = [0u8; 4];
                    wc.push(ch.encode_utf8(&mut b), Span::test_data()).unwrap();
                }
                assert_eq!(
                    wc.finish(Span::test_data()).unwrap(),
                    expected,
                    "U+0000..=U+00A0 mismatch for {c:?} + {suffix:?}"
                );
            }
        }

        let mut buf = [0u8; 16];
        for c in '\u{00A1}'..=char::MAX {
            let props = WidthCharProps::of_non_ascii(c);
            let n = c.encode_utf8(&mut buf).len();
            let s = std::str::from_utf8(&buf[..n]).unwrap();
            assert_eq!(
                usize::from(props.base_width),
                UnicodeWidthStr::width(s),
                "base_width mismatch for {c:?}"
            );

            if props.is_full_reset {
                // Verify full-reset scalars do not interact with representative right-hand states.
                for suffix in [
                    "\u{FE0F}",
                    "\u{FE0E}",
                    "\u{FE01}",
                    "\u{1F3FB}",
                    "\u{0627}",
                    "\u{200D}👨",
                    "\u{200D}ל",
                    "\u{1780}",
                    "\u{2D31}",
                    "\u{16D67}",
                ] {
                    let expected = UnicodeWidthStr::width(s) + UnicodeWidthStr::width(suffix);
                    assert_eq!(
                        probe_width_with_suffix(c, suffix),
                        expected,
                        "full_reset scalar {c:?} interacted with {suffix:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn word_compaction_preserves_hebrew_quote_and_edge_states() {
        // P1.4a regression: Hebrew_Letter + Single_Quote (`AcceptQLetter`) split across chunks
        // after exceeding `MAX_WORD_SEGMENT_BYTES` (256 bytes).
        let hebrew_quote_prefix = format!("{}'", "א".repeat(130));
        assert!(hebrew_quote_prefix.len() > MAX_WORD_SEGMENT_BYTES);

        for (label, chunk1, chunk2) in [
            ("hebrew_quote_hebrew", hebrew_quote_prefix.as_str(), "ב"),
            ("hebrew_quote_latin", hebrew_quote_prefix.as_str(), "b"),
            ("hebrew_quote_digit", hebrew_quote_prefix.as_str(), "0"),
            ("hebrew_quote_quote", hebrew_quote_prefix.as_str(), "'"),
            (
                "hebrew_quote_extend_hebrew",
                hebrew_quote_prefix.as_str(),
                "\u{0301}ב",
            ),
            (
                "hebrew_quote_zwj_emoji_latin",
                hebrew_quote_prefix.as_str(),
                "\u{200D}👨b",
            ),
            (
                "hebrew_quote_trailing_extend",
                &format!("{}'\u{0301}", "א".repeat(130)),
                "ב",
            ),
            (
                "hebrew_quote_trailing_zwj_emoji",
                &format!("{}'\u{0301}\u{200D}", "א".repeat(130)),
                "👨",
            ),
            (
                "hebrew_quote_trailing_zwj_hebrew",
                &format!("{}'\u{0301}\u{200D}", "א".repeat(130)),
                "ב",
            ),
            (
                "hebrew_dquote_hebrew",
                &format!("{}\"", "א".repeat(130)),
                "ב",
            ),
            ("letter_colon_letter", &format!("{}:", "a".repeat(300)), "b"),
            ("digit_dot_digit", &format!("{}.", "1".repeat(300)), "2"),
            (
                "letter_underscore_digit",
                &format!("{}_", "a".repeat(300)),
                "1",
            ),
            (
                "midletter_long_extend_letter",
                &format!("a:{}", "\u{0301}".repeat(200)),
                "b",
            ),
            (
                "midletter_alpha_extend_letter",
                &format!("a:\u{0345}{}", "\u{0301}".repeat(200)),
                "b",
            ),
            (
                "midletter_alpha_extend_bang",
                &format!("a:\u{0345}{}", "\u{0301}".repeat(200)),
                "!",
            ),
            ("non_word_aletter_bang", &"\u{070F}".repeat(100), "!"),
            ("non_word_aletter_letter", &"\u{070F}".repeat(100), "a"),
            (
                "non_word_aletter_colon_letter",
                &"\u{070F}".repeat(100),
                ":a",
            ),
            ("non_word_numeric_bang", &"\u{06DD}".repeat(100), "!"),
            ("non_word_numeric_digit", &"\u{06DD}".repeat(100), "1"),
            (
                "non_word_numeric_comma_digit",
                &"\u{06DD}".repeat(100),
                ",1",
            ),
            (
                "zwj_emoji_aletter_info_source",
                &format!("{}ℹ", "👨\u{200D}".repeat(60)),
                "a",
            ),
            (
                "single_ri_long_extend_ri",
                &format!("🇺{}", "\u{0301}".repeat(200)),
                "🇺\u{0345}",
            ),
            (
                "double_ri_long_extend_ri",
                &format!("🇺🇺{}", "\u{0301}".repeat(200)),
                "🇺\u{0345}",
            ),
        ] {
            let full = format!("{chunk1}{chunk2}");
            let expected = reference_counts(&full);
            let mut acc = StatsAccumulator::new();
            acc.push_chunk(chunk1, Span::test_data()).unwrap();
            assert!(
                acc.words.pending.len() <= MAX_WORD_SEGMENT_BYTES * 2,
                "word pending exceeded bound on {label}: {}",
                acc.words.pending.len()
            );
            acc.push_chunk(chunk2, Span::test_data()).unwrap();
            let got = acc.finish_counts(Span::test_data()).unwrap();
            assert_eq!(got, expected, "forced-split mismatch on {label}");
        }

        // Differential test across all UAX #29 WordCat edge states with forced compaction (>256B).
        let long_bases: &[&str] = &[
            "a",
            "א",
            "0",
            "ア",
            "_",
            " ",
            "\u{070F}",
            "\u{06DD}",
            "\u{0301}",
            "\u{0345}",
            "\u{200D}",
            "👨\u{200D}",
        ];
        let edge_tails: &[&str] = &[
            "",
            "'",
            "\"",
            ":",
            ".",
            ",",
            "_",
            "a",
            "א",
            "0",
            "ア",
            "🇺",
            "🇺🇺",
            " ",
            "!",
            "ℹ",
            "\u{0301}",
            "\u{0345}",
            "\u{200D}",
            "'\u{0301}",
            "'\u{200D}",
            "'\u{0301}\u{200D}",
            "\u{200D}ℹ",
            "\u{200D}👨",
            ":\u{0301}",
            ":\u{0345}",
        ];
        let suffixes: &[&str] = &[
            "",
            "a",
            "ב",
            "0",
            "ア",
            "_",
            "'",
            "\"",
            ":",
            ".",
            ",",
            " ",
            "!",
            "🇺",
            "👨",
            "ℹ",
            "\u{0301}ב",
            "\u{200D}👨b",
            "'ב",
            ":a",
            ",1",
            "\"ב",
        ];

        for &base in long_bases {
            let repeat_n = (MAX_WORD_SEGMENT_BYTES / base.len()) + 2;
            let prefix_core = base.repeat(repeat_n);
            for &tail in edge_tails {
                let chunk1 = format!("{prefix_core}{tail}");
                for &suffix in suffixes {
                    let full = format!("{chunk1}{suffix}");
                    let expected = full.unicode_words().count() as u64;
                    let mut wc = WordCounter::new();
                    wc.push(&chunk1, Span::test_data()).unwrap();
                    assert!(
                        wc.pending.len() <= MAX_WORD_SEGMENT_BYTES * 2,
                        "word pending unbounded for base={base:?} tail={tail:?}: {}",
                        wc.pending.len()
                    );
                    wc.push(suffix, Span::test_data()).unwrap();
                    let got = wc.finish(Span::test_data()).unwrap();
                    assert_eq!(
                        got, expected,
                        "word compaction mismatch for base={base:?} tail={tail:?} suffix={suffix:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn word_compaction_preserves_left_boundary_before_long_second_segment() {
        // P1.4a regression (v3): `"a" + "ア".repeat(85) + "_b"` has seg0 = "a" (Letter) and
        // seg1 = "ア…ア_b" (257 bytes > MAX_WORD_SEGMENT_BYTES, Katakana -> ExtendNumLet -> Letter).
        // Compacting seg1 must not merge it leftward into seg0.
        let katakana_case = format!("a{}_b", "ア".repeat(85));
        assert_eq!(katakana_case.len(), 258);
        assert_eq!(katakana_case.unicode_words().count(), 2);

        for suffix in ["", "c", ":c", "!c", "\n"] {
            let full = format!("{katakana_case}{suffix}");
            let expected = reference_counts(&full);

            // Materialized path
            let mut single = StatsAccumulator::new();
            single.push_chunk(&full, Span::test_data()).unwrap();
            assert_eq!(
                single.finish_counts(Span::test_data()).unwrap(),
                expected,
                "materialized mismatch for katakana boundary case with suffix={suffix:?}"
            );

            // Forced split right after the 258-byte prefix
            let mut split = StatsAccumulator::new();
            split.push_chunk(&katakana_case, Span::test_data()).unwrap();
            split.push_chunk(suffix, Span::test_data()).unwrap();
            assert_eq!(
                split.finish_counts(Span::test_data()).unwrap(),
                expected,
                "forced-split mismatch for katakana boundary case with suffix={suffix:?}"
            );

            // Fine and coarse stream chunk sizes
            for chunk_size in [1, 2, 3, 7, 13, 64, 137, 258, 4096] {
                let mut reader = ChunkedReader {
                    data: full.as_bytes(),
                    chunk_size,
                };
                let mut acc = StatsAccumulator::new();
                let status = stream_utf8_reader(
                    &mut reader,
                    Span::test_data(),
                    &Signals::empty(),
                    &Signals::empty(),
                    false,
                    chunk_size,
                    |chunk| acc.push_chunk(chunk, Span::test_data()),
                )
                .unwrap();
                assert!(status.is_ok());
                assert_eq!(
                    acc.finish_counts(Span::test_data()).unwrap(),
                    expected,
                    "chunked mismatch for katakana case suffix={suffix:?} chunk_size={chunk_size}"
                );
            }
        }

        // Comprehensive 2-segment left+right boundary matrix:
        // (seg0_kind x long_seg1_pattern x next_kind) tested both materialized and forced-split.
        let seg0_kinds: Vec<String> = vec![
            "a".into(),
            "a".repeat(300),
            "א".into(),
            "א".repeat(135),
            format!("{}'", "א".repeat(130)),
            "1".into(),
            "1".repeat(300),
            "ア".into(),
            "ア".repeat(90),
            "_".into(),
            "🇺".into(),
            "!".into(),
            " ".into(),
        ];
        let long_seg1_patterns: Vec<String> = vec![
            format!("{}_b", "ア".repeat(85)),
            format!("{}_ア", "a".repeat(260)),
            format!("{}_a", "1".repeat(260)),
            format!("{}_1", "א".repeat(130)),
            format!("{}'", "א".repeat(130)),
            format!("{}'\u{0301}\u{200D}", "א".repeat(130)),
            format!(":{}", "\u{0301}".repeat(135)),
            format!(":\u{0345}{}", "\u{0301}".repeat(135)),
            format!(":{}\u{200D}", "\u{0301}".repeat(135)),
            format!("'{}", "\u{0301}".repeat(135)),
            format!("\"{}", "\u{0301}".repeat(135)),
            format!(",{}", "\u{0301}".repeat(135)),
            format!(".{}", "\u{0301}".repeat(135)),
            format!("!{}", "\u{0301}".repeat(135)),
            " ".repeat(260),
            format!("🇺{}", "\u{0301}".repeat(135)),
            format!("🇺🇺{}", "\u{0301}".repeat(135)),
            "\u{070F}".repeat(90),
            "\u{06DD}".repeat(90),
            format!("{}ℹ", "👨\u{200D}".repeat(45)),
        ];
        let next_kinds: &[&str] = &[
            "", "a", "ב", "0", "ア", "_", ":a", "\"ב", ",1", "!", "🇺", "👨", " ",
        ];

        for (i, seg0) in seg0_kinds.iter().enumerate() {
            for (j, seg1) in long_seg1_patterns.iter().enumerate() {
                let prefix = format!("{seg0}{seg1}");
                for &next in next_kinds {
                    let full = format!("{prefix}{next}");
                    let expected = full.unicode_words().count() as u64;

                    let mut wc_single = WordCounter::new();
                    wc_single.push(&full, Span::test_data()).unwrap();
                    assert_eq!(
                        wc_single.finish(Span::test_data()).unwrap(),
                        expected,
                        "2-seg materialized mismatch (seg0_idx={i}, seg1_idx={j}, next={next:?})"
                    );

                    let mut wc_split = WordCounter::new();
                    wc_split.push(&prefix, Span::test_data()).unwrap();
                    assert!(
                        wc_split.pending.len() <= MAX_WORD_SEGMENT_BYTES * 2,
                        "2-seg pending unbounded (seg0_idx={i}, seg1_idx={j}): {}",
                        wc_split.pending.len()
                    );
                    wc_split.push(next, Span::test_data()).unwrap();
                    assert_eq!(
                        wc_split.finish(Span::test_data()).unwrap(),
                        expected,
                        "2-seg forced-split mismatch (seg0_idx={i}, seg1_idx={j}, next={next:?})"
                    );
                }
            }
        }
    }

    #[test]
    fn width_counter_exact_arabic_zwnj_ligatures_and_scripts() {
        let arabic_zwnj = format!("ل{}\u{200C}ا", "\u{0301}".repeat(2050));
        let arabic_lig = format!("ل{}ا", "\u{0301}".repeat(2050));
        assert_eq!(UnicodeWidthStr::width(arabic_zwnj.as_str()), 2);
        assert_eq!(UnicodeWidthStr::width(arabic_lig.as_str()), 1);

        let samples: Vec<(&str, String)> = vec![
            ("arabic_zwnj_2050", arabic_zwnj),
            ("arabic_lig_2050", arabic_lig),
            ("arabic_zwj_blocker", format!("ل{}\u{200D}ا", "\u{0301}".repeat(20))),
            ("arabic_vs16_transparent", "ل\u{FE0F}ا".into()),
            ("arabic_vs15_vs1_mixed", "\u{2018}\u{0301}\u{FE0E}\u{FE01}ا".into()),
            ("arabic_vs16_vs15_mixed", "ل\u{FE0F}\u{FE0E}ا".into()),
            ("hebrew_alef_zwj_lamed", "א\u{200D}ל א\u{034F}\u{200D}\u{FE0F}ל".into()),
            ("buginese_ligature", "\u{1A15}\u{1A17}\u{200D}\u{1A10}".into()),
            ("khmer_coeng", "\u{1780}\u{17D2}\u{1780} \u{17D2}\u{1780} \u{17D8}".into()),
            ("kirat_rai", "\u{16D63}\u{16D67}\u{16D67} \u{16D63}\u{16D68}\u{16D67} \u{16D69}\u{16D67}".into()),
            ("lisu_tone", "\u{A4F8}\u{A4FC} \u{A4FB}\u{034F}\u{A4FD}".into()),
            ("old_turkic", "\u{10C32}\u{200D}\u{10C03}".into()),
            ("tifinagh", "\u{2D31}\u{2D7F}\u{2D31} \u{2D31}\u{200D}\u{2D31} \u{2D31}\u{2D7F}\u{200D}\u{2D31}".into()),
            ("smart_quotes_vs", "\u{2018}\u{FE01}\u{2019}\u{FE00}\u{201C}\u{FE01}\u{201D}\u{FE02}".into()),
            ("text_vs15_emoji_vs16", "❤️\u{FE0E} ☀\u{FE0F} 😀\u{FE0E} ©\u{FE0F} ®\u{FE0F} 0\u{FE0F}".into()),
            ("keycap_zwj", "1\u{FE0F}\u{20E3}\u{200D}2\u{FE0F}\u{20E3} #\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3}".into()),
            ("ri_zwj_ri", "🇺🇸\u{200D}🇯🇵 🇺🇸🇯\u{200D}🇵 🇺🇸🇯🇵🇺".into()),
            ("tag_sequence_zwj", "🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}\u{200D}🏴\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}".into()),
            ("tag_digits_zwj", "🏴\u{E0031}\u{E0032}\u{E0033}\u{E007F}\u{200D}👨".into()),
            ("crlf_variants", "\r\n\r\r\n\n\r".into()),
        ];

        for (label, sample) in &samples {
            let expected = reference_counts(sample);
            // Materialized path
            let mut single = StatsAccumulator::new();
            single.push_chunk(sample, Span::test_data()).unwrap();
            assert_eq!(
                single.finish_counts(Span::test_data()).unwrap(),
                expected,
                "materialized mismatch on {label}"
            );

            // Streamed across fine and coarse chunk boundaries
            for chunk_size in [1, 2, 3, 7, 13, 64, 4096] {
                let mut reader = ChunkedReader {
                    data: sample.as_bytes(),
                    chunk_size,
                };
                let mut acc = StatsAccumulator::new();
                let status = stream_utf8_reader(
                    &mut reader,
                    Span::test_data(),
                    &Signals::empty(),
                    &Signals::empty(),
                    false,
                    chunk_size,
                    |chunk| acc.push_chunk(chunk, Span::test_data()),
                )
                .unwrap();
                assert!(status.is_ok());
                assert_eq!(
                    acc.finish_counts(Span::test_data()).unwrap(),
                    expected,
                    "chunked mismatch on {label} (chunk_size={chunk_size})"
                );
            }
        }
    }

    #[test]
    fn randomized_differential_width_and_word_streaming() {
        let alphabet: &[&str] = &[
            "a",
            "b",
            "0",
            "9",
            "#",
            "*",
            "'",
            "\"",
            ":",
            ".",
            ",",
            "_",
            " ",
            "\r",
            "\n",
            "!",
            "א",
            "ב",
            "ל",
            "ل",
            "ا",
            "\u{0301}",
            "\u{0345}",
            "\u{034F}",
            "\u{200C}",
            "\u{200D}",
            "\u{FE01}",
            "\u{FE0E}",
            "\u{FE0F}",
            "\u{20E3}",
            "\u{2018}",
            "\u{1780}",
            "\u{17D2}",
            "\u{2D31}",
            "\u{2D7F}",
            "\u{1A10}",
            "\u{1A15}",
            "\u{1A17}",
            "\u{A4F8}",
            "\u{A4FC}",
            "\u{10C03}",
            "\u{10C32}",
            "\u{16D63}",
            "\u{16D67}",
            "\u{16D68}",
            "🇺",
            "🇯",
            "👨",
            "👩",
            "\u{1F3FB}",
            "\u{1F3F4}",
            "\u{E0067}",
            "\u{E0031}",
            "\u{E007F}",
            "ℹ",
            "\u{070F}",
            "\u{06DD}",
            "ア",
            "中",
        ];

        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        for case_idx in 0..120 {
            let len = 1 + (next_u64() as usize % 80);
            let mut s = String::new();
            for _ in 0..len {
                let tok = alphabet[next_u64() as usize % alphabet.len()];
                s.push_str(tok);
            }
            let expected = reference_counts(&s);

            for chunk_size in [1, 2, 3, 7, 19] {
                let mut reader = ChunkedReader {
                    data: s.as_bytes(),
                    chunk_size,
                };
                let mut acc = StatsAccumulator::new();
                let status = stream_utf8_reader(
                    &mut reader,
                    Span::test_data(),
                    &Signals::empty(),
                    &Signals::empty(),
                    false,
                    chunk_size,
                    |chunk| acc.push_chunk(chunk, Span::test_data()),
                )
                .unwrap();
                assert!(status.is_ok());
                assert_eq!(
                    acc.finish_counts(Span::test_data()).unwrap(),
                    expected,
                    "fuzz case {case_idx} mismatch (chunk_size={chunk_size}, s={s:?})"
                );
            }
        }
    }

    #[test]
    fn streaming_stats_matches_reference_across_chunk_sizes() {
        let samples = [
            "",
            "\n",
            "\r",
            "\r\n",
            "\r\r\n",
            "\n\r\n",
            "hello world",
            "foo\r\nbar\n\nbaz\u{0085}quux\u{000C}\u{2028}xi\u{2029}\n",
            "don't 3.14 1,000 1;2 foo:bar foo_bar a-b c/d \"quoted\" (paren) {a:1,b:2}",
            "Ame\u{0301}lie Amelie a\u{0301}\u{0302} \u{0345}  \u{0345} zero\u{200B}width",
            "👨‍👩‍👧‍👦 🇯🇵🇺🇸🇯 👋🏽 1\u{FE0F}\u{20E3} #\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3} 🏳️\u{200D}🌈",
            "لا لآ لٟٞأ א\u{200D}ל ខ្ញុំ ꓹꓼ ⵏ⵿ⴾ 今天天气真好 हिन्दी",
            "Μπορῶ νὰ φάω σπασμένα γυαλιὰ χωρὶς νὰ πάθω τίποτα.",
            "a\r\nb\r\nc\rd\ne\u{0085}f\u{000C}g\u{2028}h\u{2029}i",
        ];

        for sample in samples {
            let expected = reference_counts(sample);
            for chunk_size in [1, 2, 3, 7, 13, 64] {
                let mut reader = ChunkedReader {
                    data: sample.as_bytes(),
                    chunk_size,
                };
                let mut acc = StatsAccumulator::new();
                let status = stream_utf8_reader(
                    &mut reader,
                    Span::test_data(),
                    &Signals::empty(),
                    &Signals::empty(),
                    false,
                    chunk_size,
                    |chunk| acc.push_chunk(chunk, Span::test_data()),
                )
                .unwrap();
                assert!(status.is_ok());
                assert_eq!(
                    acc.finish_counts(Span::test_data()).unwrap(),
                    expected,
                    "mismatch for sample {sample:?} with chunk_size={chunk_size}"
                );
            }
        }
    }

    #[test]
    fn streaming_stats_bounded_carry_on_adversarial_delimiter_free_inputs() {
        let mut long_digits_keycap = "0".repeat(100_000);
        long_digits_keycap.push_str("\u{FE0F}\u{20E3}");
        let cases = [
            ("alternating_alnum", "a1".repeat(50_000)),
            ("repeated_non_ascii_letter", "é".repeat(50_000)),
            ("repeated_vs16", "\u{FE0F}".repeat(100_000)),
            ("repeated_hebrew_alef", "א".repeat(100_000)),
            (
                "arabic_zwnj_combining",
                format!("ل{}\u{200C}ا", "\u{0301}".repeat(2050)),
            ),
            (
                "arabic_lig_combining",
                format!("ل{}ا", "\u{0301}".repeat(2050)),
            ),
            ("giant_combining", format!("a{}", "\u{0301}".repeat(50_000))),
            (
                "midletter_combining",
                format!("a'{}s", "\u{0301}".repeat(20_000)),
            ),
            ("digits_keycap", long_digits_keycap),
            ("underscores", "_".repeat(100_000)),
            ("spaces", " ".repeat(100_000)),
            ("cjk", "今天天气真好".repeat(10_000)),
            ("indic_conjunct", format!("क{}", "\u{094D}ष".repeat(10_000))),
            ("zwj_emoji", format!("👨{}", "\u{200D}👩".repeat(10_000))),
            ("flags", "🇯🇵".repeat(10_000)),
            ("minified_json", r#"{"k":1,"v":"abc"}"#.repeat(5_000)),
        ];

        for (label, sample) in &cases {
            let expected = reference_counts(sample);
            for chunk_size in [137, 4096] {
                let mut reader = ChunkedReader {
                    data: sample.as_bytes(),
                    chunk_size,
                };
                let mut acc = StatsAccumulator::new();
                let mut max_word_pending = 0usize;
                let status = stream_utf8_reader(
                    &mut reader,
                    Span::test_data(),
                    &Signals::empty(),
                    &Signals::empty(),
                    false,
                    chunk_size,
                    |chunk| {
                        acc.push_chunk(chunk, Span::test_data())?;
                        max_word_pending = max_word_pending.max(acc.words.pending.len());
                        Ok(())
                    },
                )
                .unwrap();
                assert!(status.is_ok());
                assert_eq!(
                    acc.finish_counts(Span::test_data()).unwrap(),
                    expected,
                    "parity mismatch on {label} (chunk_size={chunk_size})"
                );
                assert!(
                    max_word_pending <= MAX_WORD_SEGMENT_BYTES * 2 + chunk_size,
                    "word pending unbounded on {label}: {max_word_pending}"
                );
            }
        }
    }

    #[test]
    fn stats_accumulator_checked_overflow_near_limits() {
        let span = Span::test_data();

        // Overflow u64::MAX during accumulation must return OperatorOverflow, never panic/wrap.
        let mut acc = StatsAccumulator::new();
        acc.bytes = u64::MAX;
        let err = acc.push_chunk("a", span).unwrap_err();
        assert!(matches!(err, ShellError::OperatorOverflow { .. }));

        // Overflow i64::MAX on finish must return OperatorOverflow.
        let mut acc = StatsAccumulator::new();
        acc.bytes = i64::MAX as u64;
        acc.push_chunk("a", span).unwrap();
        let err = acc.finish(span).unwrap_err();
        assert!(matches!(err, ShellError::OperatorOverflow { .. }));

        // Overflow on final `+ 1` line without trailing line ending.
        let mut acc = StatsAccumulator::new();
        acc.is_empty = false;
        acc.line_endings = u64::MAX;
        acc.ended_with_line_ending = false;
        let err = acc.finish(span).unwrap_err();
        assert!(matches!(err, ShellError::OperatorOverflow { .. }));
    }

    #[test]
    fn stream_stats_decodes_binary_and_preserves_metadata_and_diagnostics() {
        let src_span = Span::new(10, 20);
        let call_span = Span::new(30, 40);
        let md = Some(PipelineMetadata {
            data_source: DataSource::FilePath("data.bin".into()),
            content_type: Some("application/octet-stream".into()),
            ..Default::default()
        });

        // Valid UTF-8 Binary stream succeeds and preserves metadata.
        let bin_valid = ByteStream::read(
            io::Cursor::new(b"hello world\r\n".to_vec()),
            src_span,
            Signals::empty(),
            ByteStreamType::Binary,
        );
        let out = stream_stats(bin_valid, md.clone(), call_span, &Signals::empty()).unwrap();
        assert_eq!(out.metadata_ref(), md.as_ref());
        let rec = out.into_value(call_span).unwrap().into_record().unwrap();
        assert_eq!(rec.get("bytes").unwrap().as_int().unwrap(), 13);
        assert_eq!(rec.get("words").unwrap().as_int().unwrap(), 2);
        assert_eq!(rec.get("lines").unwrap().as_int().unwrap(), 1);

        // Malformed UTF-8 Binary and Unknown streams return Value::Error(OnlySupportsThisInputType { wrong_type: "binary" }) with metadata.
        let bad = vec![b'a', 0xE0, 0x80, 0xAF];
        for stream_type in [ByteStreamType::Binary, ByteStreamType::Unknown] {
            let stream = ByteStream::read(
                io::Cursor::new(bad.clone()),
                src_span,
                Signals::empty(),
                stream_type,
            );
            let out = stream_stats(stream, md.clone(), call_span, &Signals::empty()).unwrap();
            assert_eq!(out.metadata_ref(), md.as_ref());
            match out {
                PipelineData::Value(Value::Error { error, .. }, _) => {
                    assert!(matches!(
                        *error,
                        ShellError::OnlySupportsThisInputType {
                            ref exp_input_type,
                            ref wrong_type,
                            dst_span,
                            src_span: s,
                        } if exp_input_type == "string"
                            && wrong_type == "binary"
                            && dst_span == call_span
                            && s == src_span
                    ));
                }
                other => panic!("expected Value::Error, got {other:?}"),
            }
        }

        // Malformed UTF-8 tagged String stream returns direct Err(NonUtf8Custom) with exact std message.
        let expected_msg = String::from_utf8(bad.clone()).unwrap_err().to_string();
        let str_bad = ByteStream::read(
            io::Cursor::new(bad),
            src_span,
            Signals::empty(),
            ByteStreamType::String,
        );
        let err = stream_stats(str_bad, md, call_span, &Signals::empty()).unwrap_err();
        assert!(matches!(
            err,
            ShellError::NonUtf8Custom { span, ref msg } if span == src_span && msg == &expected_msg
        ));
    }

    #[cfg(feature = "os")]
    #[test]
    fn stream_stats_child_binary_keeps_crlf_and_child_exit_precedes_errors() {
        use nu_protocol::{ByteStreamSource, process::ChildProcess};
        use nu_system::ExitStatus;
        use std::io::Write;
        use std::sync::mpsc;

        let make_child_stream = |payload: &[u8], exit_code: i32, ty: ByteStreamType| {
            let (reader, mut writer) = os_pipe::pipe().unwrap();
            writer.write_all(payload).unwrap();
            drop(writer);
            let (tx, rx) = mpsc::channel();
            tx.send(Ok(ExitStatus::Exited(exit_code))).unwrap();
            let child = ChildProcess::from_raw(Some(reader), None, Some(rx), Span::test_data());
            ByteStream::new(
                ByteStreamSource::Child(Box::new(child)),
                Span::test_data(),
                Signals::empty(),
                ty,
            )
        };

        // Binary-tagged child keeps trailing CRLF (never trimmed).
        let bin_crlf = make_child_stream(b"hello world\r\n", 0, ByteStreamType::Binary);
        let out = stream_stats(bin_crlf, None, Span::test_data(), &Signals::empty()).unwrap();
        let rec = out
            .into_value(Span::test_data())
            .unwrap()
            .into_record()
            .unwrap();
        assert_eq!(rec.get("bytes").unwrap().as_int().unwrap(), 13);
        assert_eq!(rec.get("lines").unwrap().as_int().unwrap(), 1);
        assert_eq!(rec.get("words").unwrap().as_int().unwrap(), 2);

        // String/Unknown child trims one trailing CRLF.
        let unk_crlf = make_child_stream(b"hello world\r\n", 0, ByteStreamType::Unknown);
        let out = stream_stats(unk_crlf, None, Span::test_data(), &Signals::empty()).unwrap();
        let rec = out
            .into_value(Span::test_data())
            .unwrap()
            .into_record()
            .unwrap();
        assert_eq!(rec.get("bytes").unwrap().as_int().unwrap(), 11);

        // Failing child (exit 7) with invalid UTF-8 reports NonZeroExitCode for all stream types.
        for ty in [
            ByteStreamType::Binary,
            ByteStreamType::String,
            ByteStreamType::Unknown,
        ] {
            let bad_child = make_child_stream(b"\xFFtrailing", 7, ty);
            let err =
                stream_stats(bad_child, None, Span::test_data(), &Signals::empty()).unwrap_err();
            assert!(matches!(
                err,
                ShellError::NonZeroExitCode { exit_code, .. } if exit_code.get() == 7
            ));
        }
    }
}
