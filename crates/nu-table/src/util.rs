use nu_color_config::StyleComputer;

use ansitok::{ElementKind, parse_ansi};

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

    for c in text.chars() {
        match c {
            '\r' => continue,
            '\t' => {
                buf.push(' ');
                buf.push(' ');
                buf.push(' ');
                buf.push(' ');
            }
            c => {
                buf.push(c);
            }
        }
    }

    buf
}

/// Arabic Lam, the first character of every Lam-Alef ligature.
const LAM: char = 'ل';

/// The Alef variants a terminal fuses a Lam into.
const ALEF: [char; 4] = ['آ', 'أ', 'إ', 'ا'];

/// The width a terminal draws `text` with: the widest of its lines, with a
/// Lam-Alef ligature counting the two columns a terminal draws it over
/// (see [`make_cell`]).
pub fn string_display_width(text: &str) -> usize {
    text.lines()
        .map(|line| string_width(line) + count_lam_alef_pairs(line))
        .max()
        .unwrap_or(0)
}

/// Creates a table cell out of `text`, reserving the width a terminal draws
/// it with.
///
/// `unicode-width` measures an Arabic Lam-Alef ligature as a single column,
/// but a terminal draws it over two columns, one per character. A cell that
/// keeps the measured width is one column short per ligature, and every
/// border of its row drifts right (issue #18054). We therefore reserve an
/// extra column per Lam-Alef pair.
///
/// Multiline text keeps the plain measure, as `Text::exact` stores one width
/// for the whole cell, which would be wrong line by line.
pub fn make_cell(text: String) -> Text<String> {
    if !text.contains(LAM) || text.contains('\n') {
        return Text::new(text);
    }

    let width = string_display_width(&text);
    Text::exact(text, width, Vec::new())
}

/// Counts the Lam-Alef ligatures in `text`: every Lam directly followed by
/// one of the Alef variants, in the text a terminal draws. Invisible escape
/// payloads hold no ligature a terminal shows, and an escape also ends the
/// run of text a terminal shapes, so pairs are counted per visible run.
pub fn count_lam_alef_pairs(text: &str) -> usize {
    parse_ansi(text)
        .filter(|element| element.kind() == ElementKind::Text)
        .map(|element| count_lam_alef_pairs_in_run(&text[element.range()]))
        .sum()
}

fn count_lam_alef_pairs_in_run(text: &str) -> usize {
    let mut count = 0;
    let mut is_prev_lam = false;
    for c in text.chars() {
        if is_prev_lam && ALEF.contains(&c) {
            count += 1;
        }
        is_prev_lam = c == LAM;
    }

    count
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
    fn lam_alef_pairs_are_counted_per_direct_pair() {
        assert_eq!(count_lam_alef_pairs("لا"), 1);
        assert_eq!(count_lam_alef_pairs("لالا"), 2);
        assert_eq!(count_lam_alef_pairs("لأ"), 1);
        assert_eq!(count_lam_alef_pairs("لإ"), 1);
        assert_eq!(count_lam_alef_pairs("لآ"), 1);
        assert_eq!(count_lam_alef_pairs("للا"), 1);
        assert_eq!(count_lam_alef_pairs("ab"), 0);
        assert_eq!(count_lam_alef_pairs("ال"), 0);
        assert_eq!(count_lam_alef_pairs("ل ا"), 0);
        assert_eq!(count_lam_alef_pairs(""), 0);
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
        assert_eq!(count_lam_alef_pairs(linked), 0);
        assert_eq!(make_cell(String::from(linked)).width(), 5);

        // An escape ends the run a terminal shapes, so no pair reaches across
        // one: here a reset sits between the Lam and the Alef.
        let split = "\u{644}\u{1b}[0m\u{627}";
        assert_eq!(count_lam_alef_pairs(split), 0);
        assert_eq!(make_cell(String::from(split)).width(), 2);

        // A ligature inside one colored run is still drawn.
        let colored = "\u{1b}[31m\u{644}\u{627}\u{1b}[0m";
        assert_eq!(count_lam_alef_pairs(colored), 1);
    }
}
