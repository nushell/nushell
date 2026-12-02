//! One module per widget kind. Each implements [`TuiWidget`](crate::widget::TuiWidget)
//! for its definition struct and keeps its own key, mouse, render, and result
//! logic, so the session only orchestrates.

pub mod r#box;
pub mod button;
pub mod label;
pub mod log;
pub mod menu;
pub mod preview;
pub mod progress;
pub mod search;
pub mod select;
pub mod split;
pub mod tab;
pub mod table;
pub mod textbox;
pub mod tree;

use crate::session::Session;
use ansi_str::get_blocks;
use nu_explore::style::ansi_style_to_tui;
use nu_utils::strip_ansi_unlikely;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Scrollbar, ScrollbarOrientation, ScrollbarState};
use unicode_width::UnicodeWidthChar;

/// The name at the start of a widget's border title: its `--title`, else
/// `default`. `--title` is never empty (see `push_widget`), so an empty
/// result means the widget has no `--title` and `default` was empty.
pub(crate) fn custom_title<'a>(session: &'a Session, id: &str, default: &'a str) -> &'a str {
    session
        .widget(id)
        .and_then(|w| w.title.as_deref())
        .unwrap_or(default)
}

/// A bordered block with a title, colored for focus. The lines are widget
/// `id`'s `--border`, or `$env.config.tui.border_type`. The title takes the
/// border style too, so focus shows even when the lines are blank
/// (`frameless`).
pub(crate) fn framed(title: &str, focused: bool, session: &Session, id: &str) -> Block<'static> {
    let theme = &session.theme;
    let block = Block::default()
        .borders(Borders::ALL)
        .border_set(theme.border_set(session.widget(id).and_then(|w| w.border)))
        .style(theme.surface())
        .border_style(theme.border(focused));
    if title.is_empty() {
        block
    } else {
        block.title(format!(" {title} "))
    }
}

/// Draw a scrollbar thumb on the right border of a framed widget in `area`
/// when `total` lines don't fit the `page` lines it shows. `offset` is the
/// first line shown; `header` rows under the top border (a table's column
/// names) are left out of the track. The rest of the border stays as it is.
pub(crate) fn scrollbar(
    frame: &mut Frame,
    area: Rect,
    header: u16,
    offset: usize,
    total: usize,
    page: usize,
    style: Style,
) {
    let Some(height) = area.height.checked_sub(2 + header) else {
        return;
    };
    if total <= page || area.width < 2 || height == 0 {
        return;
    }
    let track = Rect {
        x: area.right() - 1,
        y: area.y + 1 + header,
        width: 1,
        height,
    };
    // Positions run from the first line to the last one a page can start at.
    let last = total - page;
    let mut state = ScrollbarState::new(last + 1)
        .position(offset.min(last))
        .viewport_content_length(page);
    // A block no `--border` outline draws, so the thumb shows on all of them.
    let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(None)
        .thumb_symbol("█")
        .thumb_style(style);
    frame.render_stateful_widget(bar, track, &mut state);
}

/// `text` with its ANSI colors drawn over `base` (see [`ansi_to_text`]), or
/// without its escapes when colors are off (`use_ansi_coloring`).
pub(crate) fn colored_text(text: &str, base: Style, colored: bool) -> Text<'static> {
    if colored {
        ansi_to_text(text, base)
    } else {
        Text::raw(strip_ansi_unlikely(text).into_owned())
    }
}

/// Text with ANSI escapes (from `nu-highlight`, `ls` colors, …) as styled
/// lines, each escape's style patched over `base` (the surface color, or a
/// table cell's own style). Escapes other than colors are dropped; see
/// [`ansi_line`]. A color runs on past a line break, as in a terminal:
/// `nu-highlight` colors a multi-line string with one escape before it.
pub(crate) fn ansi_to_text(text: &str, base: Style) -> Text<'static> {
    if !text.contains('\x1b') {
        return Text::from(
            text.split('\n')
                .map(|line| ansi_line(line, base))
                .collect::<Vec<_>>(),
        );
    }
    let mut lines = vec![Vec::new()];
    for block in get_blocks(text) {
        let style = base.patch(ansi_style_to_tui(block.style()));
        for (i, part) in strip_ansi_unlikely(block.text()).split('\n').enumerate() {
            if i > 0 {
                lines.push(Vec::new());
            }
            if let Some(line) = lines.last_mut()
                && !part.is_empty()
            {
                line.push(Span::styled(part.to_string(), style));
            }
        }
    }
    Text::from(
        lines
            .into_iter()
            .map(|spans| {
                if spans.is_empty() {
                    Line::from(Span::styled(String::new(), base))
                } else {
                    Line::from(spans)
                }
            })
            .collect::<Vec<_>>(),
    )
}

/// One line with ANSI escapes as styled spans over `base`. SGR colors
/// become span styles. Every other escape (OSC 8 hyperlinks, cursor moves,
/// …) is dropped: `get_blocks` keeps those in the block text, and ratatui
/// would print all of it but the control bytes, e.g. `]8;;https://…\here`.
pub(crate) fn ansi_line(line: &str, base: Style) -> Line<'static> {
    if !line.contains('\x1b') {
        return Line::from(Span::styled(line.to_string(), base));
    }
    let spans: Vec<Span<'static>> = get_blocks(line)
        .map(|block| {
            Span::styled(
                strip_ansi_unlikely(block.text()).into_owned(),
                base.patch(ansi_style_to_tui(block.style())),
            )
        })
        .collect();
    if spans.is_empty() {
        Line::from(Span::styled(String::new(), base))
    } else {
        Line::from(spans)
    }
}

/// `text` with a block cursor at `cursor` (in characters).
pub(crate) fn with_cursor(text: &str, cursor: usize, style: Style) -> Line<'static> {
    let cursor = cursor.min(text.chars().count());
    let mut chars = text.chars();
    let before: String = chars.by_ref().take(cursor).collect();
    let after: String = chars.collect();
    Line::from(vec![
        Span::styled(before, style),
        Span::styled("▌", style.add_modifier(Modifier::SLOW_BLINK)),
        Span::styled(after, style),
    ])
}

/// Rows of room inside a bordered list widget: the area minus its borders
/// (and header line for tables).
pub(crate) fn inner_rows(area: Option<&ratatui::layout::Rect>, chrome_lines: u16) -> usize {
    area.map(|a| a.height.saturating_sub(chrome_lines) as usize)
        .unwrap_or(10)
        .max(1)
}

/// Columns of room inside a bordered widget.
pub(crate) fn inner_width(area: Option<&ratatui::layout::Rect>) -> usize {
    area.map(|a| a.width.saturating_sub(2) as usize)
        .unwrap_or(80)
        .max(1)
}

/// Split a styled line into rows of at most `width` columns, breaking
/// between characters. An empty line is one row. Widgets that must know
/// exactly how many rows a line takes (a log following its tail) wrap with
/// this instead of ratatui's word wrap.
pub(crate) fn wrap_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for span in &line.spans {
        let mut text = String::new();
        for c in span.content.chars() {
            let w = c.width().unwrap_or(0);
            if used + w > width && used > 0 {
                if !text.is_empty() {
                    current.push(Span::styled(std::mem::take(&mut text), span.style));
                }
                rows.push(Line::from(std::mem::take(&mut current)));
                used = 0;
            }
            text.push(c);
            used += w;
        }
        if !text.is_empty() {
            current.push(Span::styled(text, span.style));
        }
    }
    if rows.is_empty() || !current.is_empty() {
        rows.push(Line::from(current));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    #[test]
    fn wrap_line_breaks_between_characters() {
        let line = Line::from("abcdefgh");
        let rows = wrap_line(&line, 3);
        let texts: Vec<String> = rows.iter().map(|l| l.to_string()).collect();
        assert_eq!(texts, ["abc", "def", "gh"]);
        assert_eq!(wrap_line(&Line::from(""), 3).len(), 1);
        assert_eq!(wrap_line(&Line::from("abc"), 3).len(), 1);
    }

    #[test]
    fn ansi_line_drops_hyperlink_escapes_and_keeps_colors() {
        use ratatui::style::Color;
        let theme = Theme::default();
        // `ansi link` ends OSC 8 with ESC `\`; glow ends it with BEL and adds
        // an `id=` parameter. `grep --color` adds erase-in-line (`ESC [K`).
        let st = "\x1b]8;;https://x.dev\x1b\\here\x1b]8;;\x1b\\ after";
        let bel = "\x1b[32m\x1b]8;id=7;https://x.dev\x07here\x1b]8;;\x07 after\x1b[0m";
        let erase = "here\x1b[K after";
        for text in [st, bel, erase] {
            assert_eq!(
                ansi_line(text, theme.surface()).to_string(),
                "here after",
                "{text:?}"
            );
        }
        let line = ansi_line(bel, theme.surface());
        assert!(
            line.spans.iter().all(|s| s.style.fg == Some(Color::Green)),
            "{line:?}"
        );
    }

    #[test]
    fn ansi_text_carries_a_color_past_a_line_break() {
        use ratatui::style::Color;
        let theme = Theme::default();
        // `nu-highlight` of `x "a⏎b"⏎y`: one escape colors the whole string.
        let text = ansi_to_text("x \x1b[32m\"a\nb\"\x1b[0m\n\ny", theme.surface());
        let lines: Vec<String> = text.lines.iter().map(|l| l.to_string()).collect();
        assert_eq!(lines, ["x \"a", "b\"", "", "y"]);
        let fg = |line: usize| text.lines[line].spans[0].style.fg;
        assert_eq!(fg(1), Some(Color::Green));
        assert_ne!(fg(3), Some(Color::Green));
    }
}
