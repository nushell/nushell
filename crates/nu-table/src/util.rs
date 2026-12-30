use nu_color_config::StyleComputer;

use tabled::{
    grid::{
        ansi::{ANSIBuf, ANSIStr},
        records::vec_records::Text,
        util::string::get_text_width,
    },
    settings::{
        Color,
        width::{Truncate, Wrap},
    },
};

use crate::common::get_leading_trailing_space_style;

pub fn string_width(text: &str) -> usize {
    get_text_width(text)
}

pub fn string_wrap(text: &str, width: usize, keep_words: bool) -> String {
    if text.is_empty() {
        return String::new();
    }

    let text_width = string_width(text);
    if text_width <= width {
        return text.to_owned();
    }

    Wrap::wrap(text, width, keep_words)
}

pub fn string_expand(text: &str, width: usize) -> String {
    use std::{borrow::Cow, iter::repeat_n};
    use tabled::grid::util::string::{get_line_width, get_lines};

    get_lines(text)
        .map(|line| {
            let length = get_line_width(&line);

            if length < width {
                let mut line = line.into_owned();
                let remain = width - length;
                line.extend(repeat_n(' ', remain));
                Cow::Owned(line)
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn string_truncate(text: &str, width: usize) -> String {
    let line = match text.lines().next() {
        Some(line) => line,
        None => return String::new(),
    };

    Truncate::truncate(line, width).into_owned()
}

pub fn clean_charset(text: &str) -> String {
    // TODO: We could make an optimization to take a String and modify it
    //       We could check if there was any changes and if not make no allocations at all and don't change the origin.
    //       Why it's not done...
    //       Cause I am not sure how the `if` in a loop will affect performance.
    //       So it's better be profiled, but likely the optimization be worth it.
    //       At least because it's a base case where we won't change anything....

    // allocating at least the text size,
    // in most cases the buf will be a copy of text anyhow.
    //
    // but yes sometimes we will alloc more then necessary.
    // We could shrink it but...it will be another realloc which make no scense.
    let mut buf = String::with_capacity(text.len());

    // note: (Left just in case)
    // note: This check could be added in order to cope with emojie issue.
    // if c < ' ' && c != '\u{1b}' {
    //    continue;
    // }

    let mut rest = text;
    while let Some(pos) = rest.find(['\r', '\t', '\x1b']) {
        buf.push_str(&rest[..pos]);
        rest = &rest[pos..];
        match rest.as_bytes()[0] {
            b'\t' => {
                buf.push_str("    ");
                rest = &rest[1..];
            }
            b'\x1b' => {
                // Non-SGR CSI sequences (such as `\x1b[K` emitted by `ls --color=force`)
                // are placed inside text blocks by `ansi-str` during wrapping, which
                // desynchronizes line widths and can overflow column calculations.
                if let Some(len) = crate::table::control_sequence_len(rest)
                    && rest.as_bytes()[len - 1] != b'm'
                {
                    rest = &rest[len..];
                } else {
                    // `ansitok` reads a control or non-ASCII byte that follows an ESC
                    // as part of the escape sequence and then reports offsets inside a
                    // UTF-8 character, which panics in `papergrid`. Keep the ESC only
                    // before an SGR, or before intermediates and a final byte.
                    let keep = if rest.starts_with("\x1b[") {
                        crate::table::control_sequence_len(rest).is_some()
                    } else {
                        let mut after = rest
                            .bytes()
                            .skip(1)
                            .skip_while(|b| (0x20..=0x2f).contains(b));
                        matches!(after.next(), None | Some(0x30..=0x7e))
                    };
                    if keep {
                        buf.push('\x1b');
                    }
                    rest = &rest[1..];
                }
            }
            // `\r`
            _ => rest = &rest[1..],
        }
    }
    buf.push_str(rest);

    buf
}

// The Joining_Group=Lam letters treated as the start of a ligature by unicode-width.
const LAMS: [char; 8] = [
    '\u{0644}', '\u{06b5}', '\u{06b6}', '\u{06b7}', '\u{06b8}', '\u{076a}', '\u{08a6}', '\u{08c7}',
];

/// Measures the widest line for terminals that give Lam and Alef one column
/// each. Measure a copy with non-joining, one-column letters: unicode-width
/// handles the Alef variants and any transparent marks, and tabled ignores
/// escape sequences. The displayed text is never changed.
pub fn string_display_width(text: &str) -> usize {
    string_width(&text.replace(LAMS, "l"))
}

/// Keeps the original cell text and adjusts only its cached single-line width.
/// Wrapping, truncation, multiline, expanded and collapsed tables are not covered.
pub fn make_cell(text: String) -> Text<String> {
    if !text.contains(LAMS) || text.contains('\n') {
        return Text::new(text);
    }

    let width = string_display_width(&text);
    Text::exact(text, width, Vec::new())
}

pub fn colorize_space(data: &mut [Vec<Text<String>>], style_computer: &StyleComputer<'_>) {
    let style = match get_leading_trailing_space_style(style_computer).color_style {
        Some(color) => color,
        None => return,
    };

    let style = ANSIBuf::from(convert_style(style));
    let style = style.as_ref();
    if style.is_empty() {
        return;
    }

    colorize_list(data, style, style);
}

pub fn colorize_space_str(text: &mut String, style_computer: &StyleComputer<'_>) {
    let style = match get_leading_trailing_space_style(style_computer).color_style {
        Some(color) => color,
        None => return,
    };

    let style = ANSIBuf::from(convert_style(style));
    let style = style.as_ref();
    if style.is_empty() {
        return;
    }

    *text = colorize_space_one(text, style, style);
}

fn colorize_list(data: &mut [Vec<Text<String>>], lead: ANSIStr<'_>, trail: ANSIStr<'_>) {
    for row in data.iter_mut() {
        for cell in row {
            let buf = colorize_space_one(cell.as_ref(), lead, trail);
            *cell = make_cell(buf);
        }
    }
}

fn colorize_space_one(text: &str, lead: ANSIStr<'_>, trail: ANSIStr<'_>) -> String {
    use fancy_regex::Captures;
    use fancy_regex::Regex;
    use std::sync::LazyLock;

    static RE_LEADING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)(?P<beginsp>^\s+)").expect("error with leading space regex")
    });
    static RE_TRAILING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)(?P<endsp>\s+$)").expect("error with trailing space regex")
    });

    let mut buf = text.to_owned();

    if !lead.is_empty() {
        buf = RE_LEADING
            .replace_all(&buf, |cap: &Captures<'_, str>| {
                let spaces = cap.get(1).expect("valid").as_str();
                format!("{}{}{}", lead.get_prefix(), spaces, lead.get_suffix())
            })
            .into_owned();
    }

    if !trail.is_empty() {
        buf = RE_TRAILING
            .replace_all(&buf, |cap: &Captures<'_, str>| {
                let spaces = cap.get(1).expect("valid").as_str();
                format!("{}{}{}", trail.get_prefix(), spaces, trail.get_suffix())
            })
            .into_owned();
    }

    buf
}

pub fn convert_style(style: nu_ansi_term::Style) -> Color {
    Color::new(style.prefix().to_string(), style.suffix().to_string())
}

pub fn is_color_empty(c: &Color) -> bool {
    c.get_prefix().is_empty() && c.get_suffix().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabled::grid::records::vec_records::Cell;

    #[test]
    fn lam_alef_width_preserves_other_sequences() {
        for (text, width) in [
            ("لالا", 4),
            ("لأ", 2),
            ("لإ", 2),
            ("لآ", 2),
            ("للا", 3),
            ("ال", 2),
            ("ل ا", 3),
            ("ل\u{200c}ا", 2),
            ("ab", 2),
            ("", 0),
        ] {
            assert_eq!(string_display_width(text), width, "{text:?}");
        }
    }

    #[test]
    fn clean_charset_strips_non_sgr_csi_and_preserves_sgr_and_osc() {
        assert_eq!(
            clean_charset("\x1b[31mhi\x1b[0m\x1b[K"),
            "\x1b[31mhi\x1b[0m"
        );
        assert_eq!(clean_charset("a\x1b[2Jb\x1b[1;5Hc"), "abc");
        assert_eq!(clean_charset("a\r\tb"), "a    b");
        let linked = "\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\";
        assert_eq!(clean_charset(linked), linked);
        assert_eq!(clean_charset("\x1b[éK"), "[éK".to_string());
        assert_eq!(
            clean_charset("\x1bç\u{e}\u{e}\x1b[0m"),
            "ç\u{e}\u{e}\x1b[0m"
        );
    }

    #[test]
    fn table_handles_non_sgr_csi_with_wide_chars() {
        let content = (1..=80)
            .map(|i| format!("\x1b[0mdata3/{}\x1b[0m\x1b[K", "：".repeat(i)))
            .collect::<Vec<_>>()
            .join("\n");
        let mut table = crate::NuTable::new(2, 1);
        table.insert((0, 0), String::from("a"));
        table.insert((1, 0), clean_charset(&content));
        table.set_trim(nu_protocol::TrimStrategy::Wrap {
            try_to_keep_words: true,
        });
        let out = table.draw(90);
        assert!(out.is_some());
    }

    #[test]
    fn table_handles_invalid_escape_before_multibyte_char() {
        let mut table = crate::NuTable::new(5, 1);
        table.insert((0, 0), String::from("a"));
        table.insert((1, 0), clean_charset("\x1bç\u{e}\u{e}\x1b[0m"));
        table.insert((2, 0), clean_charset("\x1b]0;title\x1bç\u{7}a"));
        table.insert((3, 0), clean_charset("\x1b(ç\u{e}\u{e}\u{e}\x1b"));
        table.insert((4, 0), clean_charset("\x1b[ç\u{e}\u{e}\u{e}\x1b"));
        assert!(table.draw(200).is_some());
    }

    #[test]
    fn make_cell_reserves_a_column_per_ligature() {
        assert_eq!(make_cell(String::from("ab")).width(), 2);
        assert_eq!(make_cell(String::from("لا")).width(), 2);
        assert_eq!(make_cell(String::from("لالا")).width(), 4);
        assert_eq!(make_cell(String::from("ل ا")).width(), 3);
        // Multiline cells keep the plain measure.
        assert_eq!(make_cell(String::from("لا\nab")).width(), 2);
    }

    #[test]
    fn display_width_takes_the_widest_line() {
        assert_eq!(string_display_width("لا"), 2);
        assert_eq!(string_display_width("لا\nab"), 2);
        assert_eq!(string_display_width("ab\nلا"), 2);
        assert_eq!(string_display_width(""), 0);
    }

    #[test]
    fn invisible_ansi_payloads_hold_no_ligature() {
        let linked = "\u{1b}]8;;https://example.com/لا\u{1b}\\label\u{1b}]8;;\u{1b}\\";
        assert_eq!(string_display_width(linked), 5);
        assert_eq!(make_cell(String::from(linked)).width(), 5);

        // An escape ends the run a terminal shapes, so no pair reaches across
        // one: here a reset sits between the Lam and the Alef.
        let split = "\u{644}\u{1b}[0m\u{627}";
        assert_eq!(string_display_width(split), 2);
        assert_eq!(make_cell(String::from(split)).width(), 2);

        // A ligature inside one colored run is still drawn.
        let colored = "\u{1b}[31m\u{644}\u{627}\u{1b}[0m";
        assert_eq!(string_display_width(colored), 2);
    }
}
