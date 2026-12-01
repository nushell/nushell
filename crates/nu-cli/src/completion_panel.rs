//! The completion panel: a small framed list under the word being completed, with a preview of the
//! selected suggestion flowing out of it to the right in the same frame. The selected suggestion's
//! description goes on the hint line.

use crate::completions::{Detail, Details, ENV_VAR_SOURCE, Origin, TAKES, cut};
use crate::status_line::{StatusStyles, type_parts};
use nu_ansi_term::{Color, Style};
use nu_color_config::{color_record_to_nustyle, get_shape_color, lookup_ansi_color_style};
use nu_protocol::{Config, SuggestionKind, Type, Value, engine::CommandType};
use nu_table::{string_truncate, string_width};
use reedline::{
    DefaultPanel, Hit, Panel, PanelStyle, Preview, Region, Suggestion, View, scroll_list,
    scroll_window,
};
use std::{path::is_separator, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Rows the frame of the list takes: its top and bottom edges.
const BORDER_ROWS: u16 = 2;

/// Columns the frame takes around its rows: an edge and a space on each side.
const FRAME_COLUMNS: usize = 4;

/// The narrowest screen the framed list is drawn on.
const MIN_WIDTH: u16 = 12;

/// The narrowest the list is inside its frame, so the count of the rest fits in its bottom edge.
const MIN_INNER: usize = 8;

/// The fewest columns of rows a preview needs to flow out to the right of the list. With less
/// room, on a screen too narrow, it goes under the list instead.
const MIN_BESIDE: usize = 26;

/// The rows the preview of the token under the cursor takes at least, the screen scrolling for
/// them if it must.
const HOVER_ROWS: u16 = 10;

/// The widest the values of the list get, as a share of the screen's width, in percent. A longer
/// value is cut in the middle.
const VALUE_SHARE: usize = 40;

/// The fewest columns the values may be cut to.
const MIN_VALUE: usize = 24;

/// The widest an extra field of a custom completer's suggestions gets.
const FIELD_COLUMNS: usize = 24;

/// The columns the marks take: the two between cells, and a glyph.
const MARK_COLUMNS: usize = 2 + 1;

/// The mark at the end of the row of a suggestion that the cache remembered from an earlier
/// request, so that it may have changed since. Dim, like the frame: a quiet glyph and not a tag.
const CACHED_MARK: &str = "↻";

/// The mark of a suggestion derived from values in the data of a pipeline, such as those a
/// column holds: another row, or another run, may hold others. Dim, like [`CACHED_MARK`].
const DERIVED_MARK: &str = "≈";

/// The mark at the end of the row of a suggestion of `origin`, if it has one, and what the hint
/// line says of it while it is selected.
fn mark(origin: Origin) -> Option<(&'static str, &'static str)> {
    match origin {
        Origin::Live => None,
        Origin::Cached => Some((CACHED_MARK, "cached")),
        Origin::Derived => Some((DERIVED_MARK, "from data")),
    }
}

/// Marks an answer whose rows the list numbers: that of a menu of the `list` layout, whose rows a
/// selector such as `!2` typed after the word picks.
pub(crate) struct Numbered;

/// The columns of rows a preview may have flowing out of a list `list_cols` wide on a screen
/// `screen` wide: the list's right edge is the preview's left one.
fn beside_room(screen: usize, list_cols: usize) -> usize {
    screen.saturating_sub(list_cols - 1 + FRAME_COLUMNS)
}

/// Draws the suggestions as a compact framed list at the start of the word they complete: each
/// value in the colour the line will give it once inserted, and the fields a custom completer
/// returned beyond the ones the engine reads in dim columns. What the selected one is for is the
/// hint line's. A suggestion that the cache remembered, or that was read from the values of a
/// pipeline's data, has a dim mark at the end of its row (`↻`, `≈`), as neither can be quite
/// as accurate as what is read live. A preview of it flows out of the list's right edge, in the
/// same frame. Without room for the frame it falls back to a strip of values on one row.
pub(crate) struct NuPanel {
    /// Formats the values of the extra fields, and colours the values.
    config: Arc<Config>,
    style: PanelStyle,
    /// The frame, the extra fields and the hint: quiet, like the status line.
    dim: Style,
    /// The names of types, as the status line colours them.
    types: Style,
    /// How the line highlights the kinds of suggestion.
    kinds: Kinds,
    /// Whether the rows of every list show their numbers, which a row selector such as `!2` typed
    /// after the word picks: when the completion menu is of the `list` layout. An answer marked
    /// [`Numbered`] shows them too.
    numbered: bool,
    strip: DefaultPanel,
    /// Where the list and the preview were last drawn, for clicks.
    placed: Placed,
    /// The answer the list last drew and how it was scrolled.
    drawn: Option<Drawn>,
}

/// How the list of one answer has been sized. While that answer is shown the list, as wide as the
/// rows it shows, grows to fit a longer row and does not shrink back. Where its window is belongs
/// to the view, which keeps it from one paint to the next.
struct Drawn {
    /// The answer, told by its length and first value.
    answer: (usize, String),
    /// The rows shown so far, which size the list.
    sizing: std::ops::Range<usize>,
}

/// The styles of the kinds of suggestion: how the line will highlight each once it is inserted.
struct Kinds {
    command: Style,
    keyword: Style,
    external: Style,
    flag: Style,
    variable: Style,
    operator: Style,
}

impl Kinds {
    fn new(config: &Config) -> Self {
        let shape = |name: &str| get_shape_color(name, config);
        Self {
            command: shape("shape_internalcall"),
            keyword: shape("shape_keyword"),
            external: shape("shape_external"),
            flag: shape("shape_flag"),
            variable: shape("shape_variable"),
            operator: shape("shape_operator"),
        }
    }
}

/// A rectangle of the panel's rows and columns.
#[derive(Debug, Default, Clone, Copy)]
struct Rect {
    left: u16,
    top: u16,
    width: u16,
    height: u16,
}

impl Rect {
    /// Where (`row`, `column`) lies in the rectangle, if it does.
    fn locate(&self, row: u16, column: u16) -> Option<(u16, u16)> {
        let (row, column) = (row.checked_sub(self.top)?, column.checked_sub(self.left)?);
        (row < self.height && column < self.width).then_some((row, column))
    }

    /// Whether (`row`, `column`), relative to the rectangle, is on its frame.
    fn on_frame(&self, (row, column): (u16, u16)) -> bool {
        row == 0 || row + 1 == self.height || column == 0 || column + 1 == self.width
    }
}

/// Where the list and the preview were drawn.
#[derive(Debug, Default)]
struct Placed {
    /// The suggestions on the rows of the list, as indices into the answer.
    listed: std::ops::Range<usize>,
    /// The frame of the list.
    list: Rect,
    /// The frame of the preview, if there is one, and whether it has a fold label.
    preview: Option<(Rect, bool)>,
    /// The preview's rows drawn whole, once it is scrolled: not the last one when a count of the
    /// rows below took its place.
    preview_rows: std::ops::Range<usize>,
}

/// The columns of the list, from the suggestions that size it.
struct Columns {
    /// Width of the values.
    value: usize,
    /// The extra fields shown, with their widths.
    fields: Vec<(String, usize)>,
    /// Width of the types beside cell paths and variables, none when 0.
    types: usize,
    /// Whether the last column, the mark of the suggestions that are not live, is there.
    marks: bool,
    /// Width of the numbers before the values, none when 0.
    numbers: usize,
}

impl Columns {
    /// Columns between the edges of the frame: a space around the cells, two between them.
    fn inner(&self) -> usize {
        let fields: usize = self.fields.iter().map(|(_, cols)| 2 + cols).sum();
        let types = if self.types > 0 { 2 + self.types } else { 0 };
        let marks = if self.marks { MARK_COLUMNS } else { 0 };
        let numbers = if self.numbers > 0 {
            self.numbers + 1
        } else {
            0
        };
        (2 + numbers + self.value + fields + types + marks).max(MIN_INNER)
    }
}

/// A framed part of the panel, its edges not yet drawn.
struct Block {
    /// The cells between the side edges, each `inner` columns wide.
    body: Vec<String>,
    inner: usize,
    /// What the top edge says: the directory every path listed is in.
    title: String,
    /// What the bottom edge says: how many more there are, or the preview's fold.
    label: String,
}

/// Where a row of a [`Block`] is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Part {
    Top,
    Body(usize),
    Bottom,
    /// Below the block.
    Gone,
}

impl Block {
    /// What is at `row` of the block when it is drawn from the top.
    fn part(&self, row: usize) -> Part {
        match row {
            0 => Part::Top,
            row if row <= self.body.len() => Part::Body(row - 1),
            row if row == self.body.len() + 1 => Part::Bottom,
            _ => Part::Gone,
        }
    }
}

impl NuPanel {
    /// A panel styled by the `style` record of the configured completion menu, if there is one,
    /// with kinds coloured from `config`'s `color_config`, and framed in `dim`, the style of the
    /// status line.
    pub(crate) fn new(config: &Arc<Config>, dim: Style) -> Self {
        // The selection is a bar in the colour of the status line, which no prompt or highlight
        // of the line shares.
        let bar = dim.foreground.unwrap_or(Color::Fixed(67));
        let mut style = PanelStyle {
            text: Style::new(),
            selected: Style::new().fg(Color::White).on(bar).bold(),
            description: dim,
            matched: Style::new().underline(),
        };
        let configured = config.menus.iter().find(|menu| {
            matches!(
                menu.name.as_str(),
                Ok("completion_menu" | "ide_completion_menu")
            )
        });
        // A menu of the `list` layout numbers its rows.
        let numbered = configured
            .and_then(|menu| menu.r#type.as_record().ok())
            .and_then(|kind| kind.get("layout"))
            .and_then(|layout| layout.as_str().ok())
            == Some("list");
        if let Some(Value::Record { val, .. }) = configured.map(|menu| &menu.style) {
            let read = |key: &str| val.get(key).map(style_of);
            if let Some(text) = read("text") {
                style.text = text;
            }
            if let Some(selected) = read("selected_text") {
                style.selected = selected;
            }
            if let Some(description) = read("description_text") {
                style.description = description;
            }
            if let Some(matched) = read("match_text") {
                style.matched = matched;
            }
        }
        Self {
            config: Arc::clone(config),
            dim,
            types: config
                .color_config
                .get("status_line_type")
                .map(style_of)
                .unwrap_or_else(StatusStyles::default_types),
            kinds: Kinds::new(config),
            numbered,
            strip: DefaultPanel::new(style.clone()).with_numbers(numbered),
            style,
            placed: Placed::default(),
            drawn: None,
        }
    }

    /// The window of `rows` rows of `items` the list shows for `view`, from the offset the view
    /// keeps and with the selection in it a margin from its edge, and the rows to size the list
    /// over: those, and the ones shown before while the same answer is scrolled.
    fn window(
        &mut self,
        view: &View<'_>,
        items: &[Suggestion],
        rows: usize,
    ) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        let answer = (
            items.len(),
            items
                .first()
                .map(|item| item.value.clone())
                .unwrap_or_default(),
        );
        let window = scroll_list(
            items.len(),
            rows,
            view.list_offset,
            view.selected,
            view.list_scrolloff,
        );
        let before = self.drawn.take().filter(|drawn| drawn.answer == answer);
        let sizing = match &before {
            Some(drawn) => drawn.sizing.start.min(window.start)..drawn.sizing.end.max(window.end),
            None => window.clone(),
        };
        self.drawn = Some(Drawn {
            answer,
            sizing: sizing.clone(),
        });
        (window, sizing)
    }

    /// How the columns of the list are laid out within `inner` columns, over the rows `sizing`
    /// of `items`.
    fn columns(
        &self,
        items: &[Suggestion],
        details: Option<&Details>,
        sizing: std::ops::Range<usize>,
        inner: usize,
        numbered: bool,
    ) -> Columns {
        let detail = |index: usize| details.and_then(|details| details.0.get(index));
        let sized = || {
            (items.iter().enumerate())
                .skip(sizing.start)
                .take(sizing.len())
        };
        // The numbers line up on the widest, the last row's.
        let numbers = match numbered {
            true => items.len().saturating_sub(1).to_string().len(),
            false => 0,
        };
        let room = inner.saturating_sub(2 + numbers + usize::from(numbers > 0));
        let value = sized()
            .map(|(index, item)| cell_width(item, detail(index)))
            .max()
            .unwrap_or(0)
            .min((inner * VALUE_SHARE / 100).max(MIN_VALUE))
            .min(room);
        let types: Vec<Option<String>> = sized()
            .map(|(index, item)| suggestion_type(item, detail(index)))
            .collect();
        // A type every row has tells none of them apart.
        let same = types.len() > 1 && types.windows(2).all(|pair| pair[0] == pair[1]);
        let types = match same {
            true => 0,
            false => types
                .iter()
                .flatten()
                .map(|ty| ty.width())
                .max()
                .unwrap_or(0),
        };
        let types = if value + 2 + types <= room { types } else { 0 };
        let mut used = value + if types > 0 { 2 + types } else { 0 };
        let mut fields = Vec::new();
        for name in details.map(Details::columns).unwrap_or_default() {
            let cols = sized()
                .filter_map(|(index, _)| self.field(detail(index)?, name))
                .map(|text| text.width())
                .max()
                .unwrap_or(0)
                .min(FIELD_COLUMNS);
            if cols == 0 || used + 2 + cols > room {
                continue;
            }
            used += 2 + cols;
            fields.push((name.to_owned(), cols));
        }
        // The marks come last, and give way first, as they are the quietest.
        let marked = sized()
            .any(|(index, _)| detail(index).is_some_and(|detail| mark(detail.origin).is_some()));
        Columns {
            value,
            fields,
            types,
            marks: marked && used + MARK_COLUMNS <= room,
            numbers,
        }
    }

    /// The extra field `name` of a suggestion, on one line.
    fn field(&self, detail: &Detail, name: &str) -> Option<String> {
        let text = detail
            .fields
            .as_ref()?
            .get(name)?
            .to_expanded_string(", ", &self.config);
        Some(shown(&text))
    }

    /// The colour of a suggestion by what it is, the way the line highlights it once inserted:
    /// commands, flags, variables, and values by their type. Paths come coloured by `LS_COLORS`
    /// already, in the style of the suggestion.
    fn kind_style(&self, detail: Option<&Detail>) -> Option<Style> {
        let detail = detail?;
        let kinds = &self.kinds;
        Some(match detail.kind.as_ref()? {
            SuggestionKind::Command(CommandType::External, _) => kinds.external,
            SuggestionKind::Command(CommandType::Keyword, _) => kinds.keyword,
            SuggestionKind::Command(..) => kinds.command,
            SuggestionKind::Flag => kinds.flag,
            SuggestionKind::Variable => kinds.variable,
            SuggestionKind::Operator => kinds.operator,
            SuggestionKind::Value(_) if detail.source.as_deref() == Some(ENV_VAR_SOURCE) => {
                kinds.variable
            }
            SuggestionKind::Value(ty) => {
                let name = match ty {
                    Type::Int | Type::Number => "shape_int",
                    Type::Float => "shape_float",
                    Type::Bool => "shape_bool",
                    Type::String | Type::Any => "shape_string",
                    Type::Range => "shape_range",
                    Type::Date => "shape_datetime",
                    Type::Nothing => "shape_nothing",
                    Type::Binary => "shape_binary",
                    Type::Glob => "shape_globpattern",
                    // The line has no shape of their own for these, so their colour as values.
                    Type::Filesize => "filesize",
                    Type::Duration => "duration",
                    _ => return None,
                };
                get_shape_color(name, &self.config)
            }
            SuggestionKind::Directory
            | SuggestionKind::File
            | SuggestionKind::Module
            | SuggestionKind::CellPath => return None,
        })
    }

    /// The cells of `item` between the edges of the frame, `columns.inner()` wide.
    fn row(
        &self,
        index: usize,
        item: &Suggestion,
        detail: Option<&Detail>,
        columns: &Columns,
        selected: bool,
        ansi: bool,
    ) -> String {
        // A selected row is one bar, spaces included.
        let bar = |text: &str, style: Style| {
            let style = if selected { self.style.selected } else { style };
            paint(ansi.then_some(style), text)
        };
        let spaces = |count: usize| bar(&" ".repeat(count), Style::new());
        let base = if selected {
            self.style.selected
        } else {
            item.style
                .or_else(|| self.kind_style(detail))
                .unwrap_or(self.style.text)
        };
        let fixes = detail.and_then(|detail| detail.fixes.as_deref());
        let (value, cols) = match fixes {
            // A correction reads as one: what was typed struck out, then what was meant.
            Some(typed) if cell_width(item, detail) <= columns.value => {
                let struck = if selected {
                    self.style.selected
                } else {
                    self.dim
                };
                let typed = shown(typed);
                let meant = shown(item.display_value());
                let cell = [
                    paint(ansi.then_some(struck.strikethrough()), &typed),
                    bar(" → ", self.dim),
                    paint(ansi.then_some(base), &meant),
                ]
                .concat();
                (cell, typed.width() + 3 + meant.width())
            }
            _ => highlighted(
                item,
                columns.value,
                ansi.then_some((base, self.style.matched)),
            ),
        };

        let mut row = spaces(1);
        let mut used = 1 + columns.value;
        if columns.numbers > 0 {
            let number = format!("{index:>width$} ", width = columns.numbers);
            row.push_str(&bar(&number, self.dim));
            used += columns.numbers + 1;
        }
        row.push_str(&value);
        row.push_str(&spaces(columns.value - cols));
        // A type reads as one: its names coloured, what joins them quiet.
        let typed = |text: &str| match selected || !ansi {
            true => bar(text, self.dim),
            false => (type_parts(text, self.types, self.dim).iter())
                .map(|(style, part)| paint(Some(*style), part))
                .collect(),
        };
        // A column's type follows its name, as it does in a signature.
        if columns.types > 0 {
            let text = suggestion_type(item, detail).unwrap_or_default();
            row.push_str(&spaces(2));
            row.push_str(&typed(&text));
            row.push_str(&spaces(columns.types - text.width()));
            used += 2 + columns.types;
        }
        for (name, width) in &columns.fields {
            let text = detail
                .and_then(|detail| self.field(detail, name))
                .map(|text| cut(&text, *width))
                .unwrap_or_default();
            row.push_str(&spaces(2));
            row.push_str(&match name.as_str() {
                TAKES => typed(&text),
                _ => bar(&text, self.dim),
            });
            row.push_str(&spaces(width - text.width()));
            used += 2 + width;
        }
        if columns.marks {
            let glyph = detail
                .and_then(|detail| mark(detail.origin))
                .map_or(" ", |(glyph, _)| glyph);
            row.push_str(&spaces(2));
            row.push_str(&bar(glyph, self.dim));
            used += MARK_COLUMNS;
        }
        row.push_str(&spaces(columns.inner() - used));
        row
    }

    /// A piece of the frame in the dim style.
    fn edge(&self, text: &str, ansi: bool) -> String {
        paint(ansi.then_some(self.dim), text)
    }

    /// The bottom edge of `block` between its corners, with its label in it if the label fits.
    fn bottom(&self, block: &Block, ansi: bool) -> String {
        let rules = |count: usize| self.edge(&"─".repeat(count), ansi);
        let label = &block.label;
        if label.is_empty() || label.width() + 3 > block.inner {
            return rules(block.inner);
        }
        let label = format!(" {label} ");
        format!(
            "{}{}{}",
            rules(block.inner - label.width() - 1),
            self.edge(&label, ansi),
            rules(1),
        )
    }

    /// The top edge of `block` between its corners, its title at the start, cut from the left
    /// to fit: `─ …/nu-cli/src/ ───`.
    fn top(&self, block: &Block, ansi: bool) -> String {
        let rules = |count: usize| self.edge(&"─".repeat(count), ansi);
        if block.title.is_empty() || block.inner < 6 {
            return rules(block.inner);
        }
        let title = format!(" {} ", cut_start(&block.title, block.inner - 3));
        format!(
            "{}{}{}",
            rules(1),
            self.edge(&title, ansi),
            rules(block.inner - 1 - title.width()),
        )
    }

    /// `block` in a rounded frame in the dim style.
    fn framed(&self, block: &Block, left: usize, ansi: bool) -> Vec<String> {
        let margin = " ".repeat(left);
        let edge = |text: &str| self.edge(text, ansi);
        let mut lines = Vec::with_capacity(block.body.len() + 2);
        lines.push(format!(
            "{margin}{}{}{}",
            edge("╭"),
            self.top(block, ansi),
            edge("╮")
        ));
        for row in &block.body {
            lines.push(format!("{margin}{}{row}{}", edge("│"), edge("│")));
        }
        lines.push(format!(
            "{margin}{}{}{}",
            edge("╰"),
            self.bottom(block, ansi),
            edge("╯")
        ));
        lines
    }

    /// `preview` flowing out of the right edge of `list`, in one frame: the edge between them is
    /// shared, and joins where the frames' corners meet it.
    fn joined(&self, list: &Block, preview: &Block, left: usize, ansi: bool) -> Vec<String> {
        let edge = |text: &str| self.edge(text, ansi);
        let height = list.body.len().max(preview.body.len()) + 2;
        (0..height)
            .map(|row| {
                let (own, other) = (list.part(row), preview.part(row));
                let mut line = " ".repeat(left);
                match own {
                    Part::Top => line.extend([edge("╭"), self.top(list, ansi)]),
                    Part::Body(index) => line.extend([edge("│"), list.body[index].clone()]),
                    Part::Bottom => line.extend([edge("╰"), self.bottom(list, ansi)]),
                    Part::Gone => line.push_str(&" ".repeat(list.inner + 1)),
                }
                line.push_str(&edge(match (own, other) {
                    (Part::Top, Part::Gone) => "╮",
                    (Part::Top, _) => "┬",
                    // The list goes on below the preview's bottom edge, or ends above its body.
                    (Part::Body(_), Part::Bottom) => "├",
                    (Part::Bottom, Part::Body(_)) => "┤",
                    (Part::Bottom, Part::Bottom) => "┴",
                    (Part::Bottom, Part::Gone) => "╯",
                    (Part::Gone, Part::Bottom) => "╰",
                    _ => "│",
                }));
                match other {
                    Part::Top => line.extend([self.top(preview, ansi), edge("╮")]),
                    Part::Body(index) => line.extend([preview.body[index].clone(), edge("│")]),
                    Part::Bottom => line.extend([self.bottom(preview, ansi), edge("╯")]),
                    Part::Gone => {}
                }
                line
            })
            .collect()
    }

    /// A preview with no list, as the normal modes of vi and helix show what is under the cursor:
    /// framed at the word, and moved left only as far as the screen needs.
    fn preview_alone(&mut self, view: &View<'_>) -> Vec<String> {
        let Some(preview) = view.preview.filter(|preview| !preview.is_empty()) else {
            return Vec::new();
        };
        // The last column stays empty: a row that fills the screen is laid out as wrapping onto
        // the next, which would take a row more than the panel was given.
        let screen = usize::from(view.width).saturating_sub(1);
        // Alone it takes the room the screen has without the line moving up, and a few rows
        // more only where it has fewer.
        let rows = view.rows.min(view.still_rows.max(HOVER_ROWS));
        let rows = usize::from(rows.saturating_sub(BORDER_ROWS));
        if rows == 0 {
            return Vec::new();
        }
        let (block, drawn) = self.preview_block(preview, view, rows, screen - FRAME_COLUMNS);
        let width = block.inner + 2;
        let left = usize::from(view.anchor).min(screen.saturating_sub(width));
        self.placed = Placed {
            preview: Some((
                Rect {
                    left: coord(left),
                    top: 0,
                    width: coord(width),
                    height: coord(block.body.len() + usize::from(BORDER_ROWS)),
                },
                preview.is_foldable(),
            )),
            preview_rows: drawn,
            ..Placed::default()
        };
        self.framed(&block, left, view.use_ansi_coloring)
    }

    /// The rows of a preview as a block: at most `rows` of them from `offset` on, `cols` wide,
    /// with the fold's label in the bottom edge, cut to fit if it must be, and how many rows are
    /// scrolled away above in the top one. The rows of the pick reached are drawn as a selected
    /// item is. Returns the rows drawn whole too.
    fn preview_block(
        &self,
        preview: &Preview,
        view: &View<'_>,
        rows: usize,
        cols: usize,
    ) -> (Block, std::ops::Range<usize>) {
        let shown = preview.shown(view.unfolded);
        let window = scroll_window(shown.len(), view.preview_offset, rows);
        let first = window.start;
        let mut content: Vec<String> = shown[window.clone()]
            .iter()
            .map(|row| string_truncate(row, cols))
            .collect();
        // A preview taller than the room says so in its last row, which it takes over.
        let hidden = shown.len() - window.end;
        let mut drawn = window.clone();
        if hidden > 0
            && let Some(last) = content.last_mut()
        {
            *last = paint(
                Some(self.dim),
                &cut(&format!("↓ {} below", hidden + 1), cols),
            );
            drawn.end -= 1;
        }
        let picked = |index: usize| {
            view.pick.is_some_and(|pick| {
                pick.rows.contains(&(first + index)) && drawn.contains(&(first + index))
            })
        };
        let label = preview.fold_label(view.unfolded).unwrap_or_default();
        let title = if first > 0 {
            format!("↑ {first} above")
        } else {
            String::new()
        };
        let widest = content
            .iter()
            .map(|row| string_width(row))
            .max()
            .unwrap_or(0);
        // The label and the title need a space and a rule on each side of them: widen the frame
        // for them if the screen allows, and cut them if not.
        let widest = widest.max((label.width().max(title.width()) + 1).min(cols));
        let label = cut(&label, widest.saturating_sub(1));
        let body = content
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                let fill = " ".repeat(widest - string_width(&row));
                if picked(index) {
                    // One bar, as a selected item's row is, over the row's own colours.
                    let plain = nu_utils::strip_ansi_string_unlikely(row);
                    paint(
                        view.use_ansi_coloring.then_some(self.style.selected),
                        &format!(" {plain}{fill} "),
                    )
                } else {
                    format!(" {row}{fill} ")
                }
            })
            .collect();
        let block = Block {
            body,
            inner: widest + 2,
            title,
            label,
        };
        (block, drawn)
    }
}

/// A style written as a color name or a `{fg, bg, attr}` record.
fn style_of(value: &Value) -> Style {
    match value {
        Value::String { val, .. } => lookup_ansi_color_style(val),
        Value::Record { .. } => color_record_to_nustyle(value),
        _ => Style::new(),
    }
}

/// A screen coordinate that fits the `u16`s of the panel's interface.
fn coord(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

impl Panel for NuPanel {
    fn render(&mut self, view: &View<'_>) -> Vec<String> {
        let details = view.completions.data::<Details>();
        // Paths that are all in one directory name it once, in the frame, and list only what
        // follows it.
        let shared = shared_directory(&view.completions.items, details)
            .or_else(|| shared_command(&view.completions.items, details));
        let stripped = shared.as_ref().map(|directory| {
            (view.completions.items.iter())
                .map(|item| below(item, directory))
                .collect::<Vec<_>>()
        });
        let items = stripped.as_deref().unwrap_or(&view.completions.items);
        self.placed = Placed::default();
        if view.rows == 0 || view.width < MIN_WIDTH {
            return Vec::new();
        }
        if items.is_empty() {
            return self.preview_alone(view);
        }
        let numbered = self.numbered || view.completions.data::<Numbered>().is_some();
        if view.list_rows <= BORDER_ROWS {
            self.strip = std::mem::take(&mut self.strip).with_numbers(numbered);
            return self.strip.render(&View {
                anchor: 0,
                rows: 1,
                list_rows: 1,
                preview: None,
                unfolded: false,
                ..*view
            });
        }

        let ansi = view.use_ansi_coloring;
        // The last column stays empty: a row that fills the screen is laid out as wrapping onto
        // the next, which would take a row more than the panel was given.
        let screen = usize::from(view.width).saturating_sub(1);
        let content_rows = |rows: u16| usize::from(rows.saturating_sub(BORDER_ROWS));
        let (_, sizing) = self.window(view, items, content_rows(view.list_rows));
        let mut columns = self.columns(items, details, sizing, screen - 2, numbered);
        if let Some(directory) = &shared {
            // The directory in the top edge widens the list, as far as a value may be wide.
            let widest = ((screen - 2) * VALUE_SHARE / 100).max(MIN_VALUE) + 2;
            let wanted = (directory.width() + 4).min(widest);
            columns.value += wanted.saturating_sub(columns.inner());
        }
        let inner = columns.inner();
        // A value-width floor can be wider than a narrow screen; the panel never is.
        let list_cols = (inner + 2).min(screen);
        let room = beside_room(screen, list_cols);

        // The preview flows out of the list to the right, which moves left to make room. Only a
        // screen too narrow for that puts it under the list.
        let preview = view.preview.filter(|preview| !preview.is_empty());
        let beside = preview.is_some() && room >= MIN_BESIDE;
        let under = preview.is_some() && !beside;
        let list_rows = if under {
            (view.rows / 2).clamp(BORDER_ROWS + 1, view.list_rows)
        } else {
            view.list_rows
        };
        let (window, _) = self.window(view, items, content_rows(list_rows));
        let count = window.len();
        let body = window
            .clone()
            .map(|index| {
                self.row(
                    index,
                    &items[index],
                    details.and_then(|details| details.0.get(index)),
                    &columns,
                    view.selected == Some(index),
                    ansi,
                )
            })
            .collect();
        let more = items.len() - count;
        let list = Block {
            body,
            inner,
            title: shared
                .map(|shared| shared.trim_end().to_owned())
                .unwrap_or_default(),
            label: if more > 0 {
                format!("+{more}")
            } else {
                String::new()
            },
        };
        let list_height = count + usize::from(BORDER_ROWS);
        // Beside the list, the preview runs as far as the list does, or as the screen has room for
        // without the line moving up, so that opening it does not shift the screen.
        let beside_rows = coord(list_height).max(view.still_rows).min(view.rows);
        let list_at = |left: usize| Rect {
            left: coord(left),
            top: 0,
            width: coord(list_cols),
            height: coord(list_height),
        };

        let folds = preview.is_some_and(Preview::is_foldable);
        match preview {
            Some(preview) if beside => {
                let (block, drawn) =
                    self.preview_block(preview, view, content_rows(beside_rows), room);
                let width = block.inner + 2;
                // Starts at the word, and moves left only as far as the preview needs.
                let left =
                    usize::from(view.anchor).min(screen.saturating_sub(list_cols - 1 + width));
                self.placed = Placed {
                    listed: window,
                    list: list_at(left),
                    preview: Some((
                        Rect {
                            left: coord(left + list_cols - 1),
                            top: 0,
                            width: coord(width),
                            height: coord(block.body.len() + usize::from(BORDER_ROWS)),
                        },
                        folds,
                    )),
                    preview_rows: drawn,
                };
                self.joined(&list, &block, left, ansi)
            }
            _ => {
                // Starts at the word, and moves left only as far as the screen needs.
                let left = usize::from(view.anchor).min(screen - list_cols);
                self.placed = Placed {
                    listed: window,
                    list: list_at(left),
                    preview: None,
                    preview_rows: 0..0,
                };
                let mut lines = self.framed(&list, left, ansi);
                // Under the list the preview has the rows the list leaves, and starts at the
                // list's left edge, moving left only as far as it must to be drawn whole.
                let room = view.rows.saturating_sub(coord(list_height));
                if let Some(preview) = preview.filter(|_| room > BORDER_ROWS) {
                    let (block, drawn) = self.preview_block(
                        preview,
                        view,
                        content_rows(room),
                        screen - FRAME_COLUMNS,
                    );
                    self.placed.preview_rows = drawn;
                    let width = block.inner + 2;
                    let left = left.min(screen.saturating_sub(width));
                    self.placed.preview = Some((
                        Rect {
                            left: coord(left),
                            top: coord(list_height),
                            width: coord(width),
                            height: coord(block.body.len() + usize::from(BORDER_ROWS)),
                        },
                        folds,
                    ));
                    lines.extend(self.framed(&block, left, ansi));
                }
                lines
            }
        }
    }

    /// The selected suggestion's description, or with none selected the completer's message, on
    /// the hint line, in italics. Nothing is the first one's until it is selected. A command's
    /// usage goes before its description, so what it takes is said where its parameters are,
    /// and not in its preview.
    fn hint(&mut self, view: &View<'_>) -> Option<String> {
        let first_line = |text: &str| text.lines().next().map(|line| line.trim().to_owned());
        // A lone suggestion, which shows only as what taking it would write, says what it is too,
        // unless the completer has something to say.
        let lone =
            (view.completions.items.len() == 1 && view.completions.message.is_none()).then_some(0);
        let (usage, line, note) = match view.selected.or(lone) {
            Some(index) => {
                let item = view.completions.items.get(index)?;
                let detail = view
                    .completions
                    .data::<Details>()
                    .and_then(|details| details.0.get(index));
                // What a description says past the type, which is beside the item.
                let ty = suggestion_type(item, detail);
                let line = item
                    .description
                    .as_deref()
                    .and_then(first_line)
                    .map(|line| match &ty {
                        Some(ty) => line
                            .strip_prefix(ty.as_str())
                            .and_then(|rest| {
                                rest.strip_prefix(" · ").or(rest.is_empty().then_some(""))
                            })
                            .map_or(line.clone(), str::to_owned),
                        None => line,
                    });
                // What the mark of a suggestion that is not live means, said once it is selected.
                let note = detail
                    .and_then(|detail| mark(detail.origin))
                    .map(|(glyph, said)| format!("{glyph} {said}"));
                (detail.and_then(|detail| detail.usage.clone()), line, note)
            }
            None => (
                None,
                view.completions.message.as_deref().and_then(first_line),
                None,
            ),
        };
        let line = line.filter(|line| !line.is_empty());
        let usage = usage.map(|usage| paint(Some(self.dim), &format!("  {usage}")));
        let line = line.map(|line| paint(Some(self.dim.italic()), &format!("  {line}")));
        let note = note.map(|note| paint(Some(self.dim), &format!("  {note}")));
        let hint = [usage, line, note]
            .into_iter()
            .flatten()
            .collect::<String>();
        (!hint.is_empty()).then_some(hint)
    }

    fn preview_window(&self) -> Option<std::ops::Range<usize>> {
        self.placed
            .preview
            .is_some()
            .then(|| self.placed.preview_rows.clone())
    }

    fn item_at(&self, row: u16, column: u16) -> Option<usize> {
        match self.hit_at(row, column)? {
            Hit::Item(index) => Some(index),
            _ => None,
        }
    }

    fn hit_at(&self, row: u16, column: u16) -> Option<Hit> {
        let Placed {
            listed,
            list,
            preview,
            preview_rows,
        } = &self.placed;
        if let Some((rect, folds)) = preview
            && let Some(at) = rect.locate(row, column)
        {
            return Some(if rect.on_frame(at) {
                // The label is in the bottom edge.
                if *folds && at.0 + 1 == rect.height {
                    Hit::Fold
                } else {
                    Hit::Frame
                }
            } else {
                // The rows are counted from the first one drawn, however far the preview is
                // scrolled, and the last row of a cut preview says how many are below instead of
                // being one of them.
                let shown = preview_rows.start + usize::from(at.0) - 1;
                if preview_rows.contains(&shown) {
                    Hit::Preview(shown)
                } else {
                    Hit::Frame
                }
            });
        }
        let at = list.locate(row, column)?;
        Some(if list.on_frame(at) {
            Hit::Frame
        } else {
            Hit::Item(listed.start + usize::from(at.0) - 1)
        })
    }

    /// The preview owns its frame and the cells of its columns below it; beside the list that is
    /// everything right of the list's right edge, which the two share and which stays the list's.
    /// Under the list it is every row from the preview's top edge down. The list owns the rest,
    /// the blank cells around it too, so the wheel has no dead zone on the panel.
    fn region_at(&self, row: u16, column: u16) -> Option<Region> {
        let Placed { list, preview, .. } = &self.placed;
        Some(match preview {
            // Alone, or under the list: the rows from its top edge down.
            Some((rect, _)) if rect.top >= list.height && row >= rect.top => Region::Preview,
            // Beside the list: the columns right of the shared edge.
            Some((rect, _)) if rect.top < list.height && column > rect.left => Region::Preview,
            _ => Region::List,
        })
    }

    fn list_window(&self) -> Option<std::ops::Range<usize>> {
        let listed = &self.placed.listed;
        (!listed.is_empty()).then(|| listed.clone())
    }

    /// The room for a preview: what is right of the list, or the whole screen when that is too
    /// narrow for it.
    fn preview_room(&mut self, view: &View<'_>) -> u16 {
        let items = &view.completions.items;
        if items.is_empty() || view.width < MIN_WIDTH {
            return view.width;
        }
        // The last column stays empty: a row that fills the screen is laid out as wrapping onto
        // the next, which would take a row more than the panel was given.
        let screen = usize::from(view.width).saturating_sub(1);
        let rows = usize::from(view.list_rows.saturating_sub(BORDER_ROWS));
        let (_, sizing) = self.window(view, items, rows);
        let columns = self.columns(
            items,
            view.completions.data::<Details>(),
            sizing,
            screen - 2,
            self.numbered || view.completions.data::<Numbered>().is_some(),
        );
        let list_cols = columns.inner() + 2;
        let room = if beside_room(screen, list_cols) >= MIN_BESIDE {
            // The preview's left edge is the list's right one.
            screen - (list_cols - 1)
        } else {
            screen
        };
        coord(room)
    }
}

/// The type a suggestion carries, which its description says: dim beside its name, as
/// information rather than a kind. A cell path's description is the type and then a sample,
/// `filesize · 160 B`; a variable's is the type alone, `list<string>`. A type too wide for a
/// column stays in the hint line.
fn suggestion_type(item: &Suggestion, detail: Option<&Detail>) -> Option<String> {
    let kind = detail?.kind.as_ref()?;
    let line = item.description.as_deref()?.lines().next()?.trim();
    let (ty, widest) = match kind {
        SuggestionKind::CellPath => (line.split(" · ").next()?.trim(), 16),
        SuggestionKind::Variable => (line, 24),
        _ => return None,
    };
    (ty.width() <= widest).then(|| ty.to_owned())
}

/// The columns the value cell of `item` takes whole: its shown value, after what it corrects
/// and an arrow when it is a correction.
fn cell_width(item: &Suggestion, detail: Option<&Detail>) -> usize {
    let value = shown(item.display_value()).width();
    match detail.and_then(|detail| detail.fixes.as_deref()) {
        Some(typed) => shown(typed).width() + 3 + value,
        None => value,
    }
}

/// `text` as one line, with what would move the terminal shown as spaces.
fn shown(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// `item`'s shown value cut to `cols` columns, drawn in a style and a matched-text style when
/// there are some, and the columns it took. A value that is too long loses its middle, so that
/// both ends stay, and the characters that matched keep their highlight on either side of the
/// cut.
fn highlighted(item: &Suggestion, cols: usize, styles: Option<(Style, Style)>) -> (String, usize) {
    let value = shown(item.display_value());
    let indices = item.match_indices.as_deref().unwrap_or_default();
    let kept = cut_middle(&value, cols);
    let painted = kept
        .iter()
        .map(|(grapheme, index)| {
            let style = styles.map(|(style, matched)| {
                if index.is_some_and(|index| indices.contains(&index)) {
                    Style {
                        is_underline: matched.is_underline || style.is_underline,
                        is_bold: matched.is_bold || style.is_bold,
                        foreground: matched.foreground.or(style.foreground),
                        ..style
                    }
                } else {
                    style
                }
            });
            paint(style, grapheme)
        })
        .collect();
    let width = kept.iter().map(|(grapheme, _)| grapheme.width()).sum();
    (painted, width)
}

/// The directory every item is a path in, as the items show it (`crates/nu-cli/src/`): when all
/// of them are paths, unquoted, and they share one.
fn shared_directory(items: &[Suggestion], details: Option<&Details>) -> Option<String> {
    let details = details?;
    let mut shared: Option<&str> = None;
    for (index, item) in items.iter().enumerate() {
        let kind = details.0.get(index).and_then(|detail| detail.kind.as_ref());
        let shown = item.display_value();
        if !matches!(kind, Some(SuggestionKind::File | SuggestionKind::Directory))
            || shown.starts_with(['\'', '"', '`'])
        {
            return None;
        }
        let name = (shown.trim_end_matches(is_separator))
            .rfind(is_separator)
            .map_or(0, |at| at + 1);
        let parent = &shown[..name];
        let directory = match shared {
            None => parent,
            Some(so_far) => &so_far[..common_directory(so_far, parent)],
        };
        if directory.is_empty() {
            return None;
        }
        shared = Some(directory);
    }
    shared.map(str::to_owned)
}

/// How much of `a` is a directory `b` starts with too: up to the last separator they share.
fn common_directory(a: &str, b: &str) -> usize {
    let same = (a.char_indices().zip(b.chars()))
        .take_while(|((_, x), y)| x == y)
        .last()
        .map_or(0, |((at, c), _)| at + c.len_utf8());
    a[..same].rfind(is_separator).map_or(0, |at| at + 1)
}

/// The command every subcommand listed is a subcommand of, as they show it with the space after
/// it (`cargo `), when there are two or more and the rest of the list are single words: the
/// commands the word may also be, or a completer's names for the subcommands.
fn shared_command(items: &[Suggestion], details: Option<&Details>) -> Option<String> {
    let details = details?;
    let mut shared: Option<&str> = None;
    let mut subcommands = 0;
    for (index, item) in items.iter().enumerate() {
        let kind = details.0.get(index).and_then(|detail| detail.kind.as_ref());
        if !matches!(kind, Some(SuggestionKind::Command(..))) {
            return None;
        }
        let shown = item.display_value();
        let Some(last) = shown.rfind(' ') else {
            continue;
        };
        let parent = &shown[..=last];
        let command = match shared {
            None => parent,
            // Up to the last space the two share.
            Some(so_far) => {
                let same = (so_far.char_indices().zip(parent.chars()))
                    .take_while(|((_, a), b)| a == b)
                    .last()
                    .map_or(0, |((at, c), _)| at + c.len_utf8());
                &so_far[..so_far[..same].rfind(' ').map_or(0, |at| at + 1)]
            }
        };
        if command.is_empty() {
            return None;
        }
        shared = Some(command);
        subcommands += 1;
    }
    shared.filter(|_| subcommands >= 2).map(str::to_owned)
}

/// `item` shown without the `directory` it is in, or the command it is a subcommand of, its
/// matched letters where they still are. One not in it is shown as it is.
fn below(item: &Suggestion, directory: &str) -> Suggestion {
    let shown = item.display_value();
    if !shown.starts_with(directory) {
        return item.clone();
    }
    let skipped = directory.graphemes(true).count();
    Suggestion {
        display_override: Some(shown.get(directory.len()..).unwrap_or(shown).to_owned()),
        match_indices: item.match_indices.as_ref().map(|indices| {
            (indices.iter())
                .filter_map(|index| index.checked_sub(skipped))
                .collect()
        }),
        ..item.clone()
    }
}

/// `text` cut to `cols` columns from its start, an ellipsis standing for what was cut.
fn cut_start(text: &str, cols: usize) -> String {
    if text.width() <= cols {
        return text.to_owned();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 1;
    for grapheme in text.graphemes(true).rev() {
        if used + grapheme.width() > cols {
            break;
        }
        used += grapheme.width();
        kept.push(grapheme);
    }
    kept.reverse();
    format!("…{}", kept.concat())
}

/// The graphemes of `text` that show in `cols` columns, each with its index in `text`: all of
/// them, or the start and the end around an ellipsis, which has no index.
fn cut_middle(text: &str, cols: usize) -> Vec<(&str, Option<usize>)> {
    let graphemes: Vec<(usize, &str)> = text.graphemes(true).enumerate().collect();
    if text.width() <= cols {
        return graphemes
            .into_iter()
            .map(|(index, grapheme)| (grapheme, Some(index)))
            .collect();
    }
    // The ellipsis takes a column; the start gets the odd one out.
    let room = cols.saturating_sub(1);
    let (mut head, mut head_cols) = (0, 0);
    while let Some((_, grapheme)) = graphemes.get(head) {
        if head_cols + grapheme.width() > room - room / 2 {
            break;
        }
        head_cols += grapheme.width();
        head += 1;
    }
    let (mut tail, mut tail_cols) = (graphemes.len(), 0);
    while tail > head {
        let width = graphemes[tail - 1].1.width();
        if tail_cols + width > room - head_cols {
            break;
        }
        tail_cols += width;
        tail -= 1;
    }
    let mut kept: Vec<_> = graphemes[..head]
        .iter()
        .map(|&(index, grapheme)| (grapheme, Some(index)))
        .collect();
    if cols > 0 {
        kept.push(("…", None));
    }
    kept.extend(
        graphemes[tail..]
            .iter()
            .map(|&(index, grapheme)| (grapheme, Some(index))),
    );
    kept
}

/// `text` in `style`, or bare without one.
fn paint(style: Option<Style>, text: &str) -> String {
    match style {
        Some(style) if !text.is_empty() => style.paint(text).to_string(),
        _ => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::completions::{CompletionCache, CompletionEngine};
    use nu_protocol::{ParsedMenu, Record, Span as NuSpan, engine::Stack};
    use reedline::{Completions, Span};

    fn plain(values: &[(&str, &str)]) -> Completions {
        values
            .iter()
            .map(|(value, description)| Suggestion {
                value: (*value).to_owned(),
                description: Some((*description).to_owned()),
                span: Span::new(0, 0),
                ..Suggestion::default()
            })
            .collect::<Vec<_>>()
            .into()
    }

    fn panel() -> NuPanel {
        NuPanel::new(&Arc::new(Config::default()), Style::new())
    }

    fn view(completions: &Completions, selected: Option<usize>) -> View<'_> {
        View {
            completions,
            selected,
            anchor: 0,
            width: 60,
            rows: 8,
            list_rows: 8,
            still_rows: u16::MAX,
            preview: None,
            unfolded: false,
            list_offset: 0,
            list_scrolloff: 0,
            preview_offset: 0,
            pick: None,
            use_ansi_coloring: false,
        }
    }

    fn lines(rows: &[&str]) -> Preview {
        Preview::from(rows.iter().map(|row| (*row).to_owned()).collect::<Vec<_>>())
    }

    /// A fold: `rows` shown, `more` folded away.
    fn folded(rows: &[&str], more: &[&str], summary: &str) -> Preview {
        let texts = |texts: &[&str]| texts.iter().map(|text| (*text).to_owned()).collect();
        Preview {
            rows: texts(rows),
            more: texts(more),
            summary: summary.to_owned(),
            ..Preview::default()
        }
    }

    /// Completions of `plain` with the kinds of their suggestions as the panel's data.
    fn of_kinds(pairs: &[(&str, &str)], kinds: Vec<SuggestionKind>) -> Completions {
        let details = kinds.into_iter().map(|kind| Detail {
            kind: Some(kind),
            ..Detail::default()
        });
        Completions::new(plain(pairs).items.clone()).with_data(Details(details.collect()))
    }

    /// A list menu's answer numbers its rows, lined up on the widest, for a row selector such
    /// as `!2` to pick by (nushell/nushell#19477); as does every list when the completion menu
    /// is of the `list` layout. Other lists don't.
    #[test]
    fn a_list_menu_numbers_its_rows() {
        let values: Vec<String> = (0..12).map(|index| format!("v{index}")).collect();
        let pairs: Vec<(&str, &str)> = values.iter().map(|value| (value.as_str(), "")).collect();
        let numbered = Completions::new(plain(&pairs).items.clone()).with_data(Numbered);
        let rows = panel().render(&View {
            rows: 14,
            list_rows: 14,
            ..view(&numbered, Some(1))
        });
        assert!(rows[1].starts_with("│  0 v0 "), "{rows:?}");
        assert!(rows[2].starts_with("│  1 v1 "), "{rows:?}");
        assert!(rows[11].starts_with("│ 10 v10"), "{rows:?}");

        let plain_rows = panel().render(&view(&plain(&pairs), None));
        assert!(plain_rows[1].starts_with("│ v0 "), "{plain_rows:?}");

        let list = ParsedMenu {
            name: Value::test_string("completion_menu"),
            marker: Value::test_string(""),
            only_buffer_difference: None,
            input_mode: None,
            output_mode: None,
            style: Value::test_nothing(),
            r#type: Value::test_record(nu_protocol::record! {
                "layout" => Value::test_string("list"),
            }),
            source: None,
        };
        let config = Config {
            menus: vec![list],
            ..Config::default()
        };
        let mut configured = NuPanel::new(&Arc::new(config), Style::new());
        let rows = configured.render(&view(&plain(&pairs[..3]), None));
        assert!(rows[1].starts_with("│ 0 v0 "), "{rows:?}");
    }

    #[test]
    fn paths_in_one_directory_name_it_once_in_the_top_edge() {
        let paths = |values: &[&str]| {
            let items = plain(&values.iter().map(|value| (*value, "")).collect::<Vec<_>>());
            let details = Details(
                (values.iter())
                    .map(|value| Detail {
                        kind: Some(if value.ends_with('/') {
                            SuggestionKind::Directory
                        } else {
                            SuggestionKind::File
                        }),
                        ..Detail::default()
                    })
                    .collect(),
            );
            Completions::new(items.items.clone()).with_data(details)
        };
        let shared = paths(&[
            "crates/nu-cli/src/completions/",
            "crates/nu-cli/src/repl.rs",
        ]);
        let rows = panel().render(&view(&shared, None));
        assert_eq!(rows[0], "╭─ crates/nu-cli/src/ ─╮", "{rows:#?}");
        assert_eq!(rows[1], "│ completions/         │");
        assert_eq!(rows[2], "│ repl.rs              │");

        // Paths in different directories say where each is.
        let apart = paths(&["src/lib.rs", "tests/main.rs"]);
        let rows = panel().render(&view(&apart, None));
        assert_eq!(rows[1], "│ src/lib.rs    │", "{rows:#?}");
    }

    #[test]
    fn the_list_is_framed_at_the_anchor_and_as_wide_as_what_it_holds() {
        let items = plain(&[("checkout", "switch branches"), ("cherry", "find commits")]);
        let rows = panel().render(&View {
            anchor: 4,
            ..view(&items, Some(1))
        });
        assert_eq!(
            rows,
            [
                "    ╭──────────╮",
                "    │ checkout │",
                "    │ cherry   │",
                "    ╰──────────╯"
            ]
        );
    }

    #[test]
    fn the_list_moves_left_only_as_far_as_it_must_to_fit() {
        let items = plain(&[("checkout", ""), ("cherry", "")]);
        let rows = panel().render(&View {
            anchor: 55,
            ..view(&items, None)
        });
        // The last column stays empty.
        assert_eq!(rows[0], format!("{}╭──────────╮", " ".repeat(47)));
    }

    #[test]
    fn what_did_not_fit_is_counted_inside_the_frame() {
        let items = plain(&[("a", ""), ("b", ""), ("c", ""), ("d", ""), ("e", "")]);
        let rows = panel().render(&View {
            rows: 5,
            list_rows: 5,
            ..view(&items, None)
        });
        assert_eq!(
            rows,
            [
                "╭────────╮",
                "│ a      │",
                "│ b      │",
                "│ c      │",
                "╰─── +2 ─╯"
            ]
        );
    }

    #[test]
    fn extra_fields_are_dim_columns_beside_the_value() {
        let fields = |pairs: &[(&str, &str)]| {
            Some(
                pairs
                    .iter()
                    .map(|(name, text)| {
                        (
                            (*name).to_owned(),
                            Value::string(*text, NuSpan::test_data()),
                        )
                    })
                    .collect::<Record>(),
            )
        };
        let detail = |fields| Detail {
            fields,
            ..Detail::default()
        };
        // The columns are the union of the fields, in first-seen order.
        let details = Details(vec![
            detail(fields(&[("updated", "2hr"), ("remote", "origin")])),
            detail(fields(&[("pushed", "yes"), ("remote", "fork")])),
            detail(None),
        ]);
        assert_eq!(details.columns(), ["updated", "remote", "pushed"]);
        let plain = plain(&[("main", ""), ("topic", ""), ("old", "")]);
        let items = Completions::new(plain.items.clone()).with_data(details);

        let rows = panel().render(&view(&items, None));

        assert_eq!(rows[1], "│ main   2hr  origin      │");
        assert_eq!(rows[2], "│ topic       fork    yes │");
        assert_eq!(rows[3], "│ old                     │");
    }

    /// Completions of `plain` whose suggestions are of the `origins`.
    fn of_origins(pairs: &[(&str, &str)], origins: &[Origin]) -> Completions {
        let details = origins.iter().map(|&origin| Detail {
            origin,
            ..Detail::default()
        });
        Completions::new(plain(pairs).items.clone()).with_data(Details(details.collect()))
    }

    /// What was remembered or read from data is marked, quietly, at the end of its row; what is
    /// live is not, and a list with nothing marked has no column for marks.
    #[test]
    fn a_suggestion_that_may_be_out_of_date_is_marked_at_the_end_of_its_row() {
        let marked = of_origins(
            &[("main", ""), ("dev", ""), ("1.5", "")],
            &[Origin::Live, Origin::Cached, Origin::Derived],
        );
        let rows = panel().render(&view(&marked, None));
        assert_eq!(rows[1], "│ main    │", "{rows:#?}");
        assert_eq!(rows[2], "│ dev   ↻ │", "{rows:#?}");
        assert_eq!(rows[3], "│ 1.5   ≈ │", "{rows:#?}");

        let live = of_origins(&[("main", ""), ("dev", "")], &[Origin::Live, Origin::Live]);
        let rows = panel().render(&view(&live, None));
        assert_eq!(rows[1], "│ main   │", "{rows:#?}");
    }

    /// The mark is dim, apart from the value and its colour, and a selected row keeps the bar.
    #[test]
    fn a_mark_is_dim_and_the_selected_row_keeps_its_bar() {
        let dim = Style::new().fg(Color::DarkGray);
        let marked = of_origins(
            &[("main", ""), ("dev", "")],
            &[Origin::Live, Origin::Cached],
        );
        let mut panel = NuPanel::new(&Arc::new(Config::default()), dim);
        let rows = panel.render(&View {
            use_ansi_coloring: true,
            ..view(&marked, None)
        });
        assert!(
            rows[2].contains(&dim.paint("↻").to_string()),
            "{:?}",
            rows[2]
        );

        let rows = panel.render(&View {
            use_ansi_coloring: true,
            ..view(&marked, Some(1))
        });
        let bar = panel.style.selected;
        assert!(
            rows[2].contains(&bar.paint("↻").to_string()),
            "{:?}",
            rows[2]
        );
        assert!(
            !rows[2].contains(&dim.paint("↻").to_string()),
            "{:?}",
            rows[2]
        );
    }

    /// The hint line says what the mark means once the suggestion is selected, after what the
    /// suggestion is, and nothing of it for a live one.
    #[test]
    fn the_hint_line_says_what_a_mark_means_for_the_selected_suggestion() {
        let marked = of_origins(
            &[("main", "a branch"), ("dev", ""), ("1.5", "4 rows")],
            &[Origin::Live, Origin::Cached, Origin::Derived],
        );
        let mut panel = panel();
        let hint = |panel: &mut NuPanel, selected| panel.hint(&view(&marked, Some(selected)));
        let said = |text: &str| Style::new().italic().paint(format!("  {text}")).to_string();
        assert_eq!(hint(&mut panel, 0), Some(said("a branch")));
        assert_eq!(hint(&mut panel, 1).as_deref(), Some("  ↻ cached"));
        assert_eq!(hint(&mut panel, 2), Some(said("4 rows") + "  ≈ from data"));
    }

    /// The origins of what `line` is completed to, ending at the cursor, by an engine that
    /// keeps its answers in `cache`, over a shell that has had `source` run in it.
    fn origins_at(source: &str, line: &str, cache: &CompletionCache) -> Vec<(String, Origin)> {
        let mut engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        let mut working_set = nu_protocol::engine::StateWorkingSet::new(&engine_state);
        nu_parser::parse(&mut working_set, None, source.as_bytes(), false);
        let delta = working_set.render();
        engine_state.merge_delta(delta).expect("the source merges");
        CompletionEngine::new(&engine_state, &Stack::new())
            .caching_in(cache)
            .fetch_completions_at(line, line.len())
            .into_iter()
            .map(|found| (found.suggestion.value, found.origin))
            .collect()
    }

    /// A completer that has answered the same question before is answered from the cache, and
    /// what comes of that is marked as remembered; the first time it is live.
    #[test]
    fn what_the_cache_answers_is_marked_as_cached() {
        let source = "def comp [] { [apple banana] }\ndef t [x: string@comp] {}";
        let cache = CompletionCache::default();
        let first = origins_at(source, "t ", &cache);
        assert_eq!(first.len(), 2, "{first:?}");
        assert!(
            first.iter().all(|(_, origin)| *origin == Origin::Live),
            "{first:?}"
        );

        let again = origins_at(source, "t ", &cache);
        assert_eq!(again.len(), 2, "{again:?}");
        assert!(
            again.iter().all(|(_, origin)| *origin == Origin::Cached),
            "{again:?}"
        );
    }

    /// The values of a column that a condition offers are read from the data, and the columns of
    /// a table piped in are too; commands and flags are not.
    #[test]
    fn what_is_read_from_data_is_marked_as_derived() {
        let cache = CompletionCache::default();
        let values = origins_at("", "[[a]; [x] [y]] | where a == ", &cache);
        assert_eq!(values.len(), 2, "{values:?}");
        assert!(
            values.iter().all(|(_, origin)| *origin == Origin::Derived),
            "{values:?}"
        );

        let columns = origins_at("", "[[abc]; [x]] | where a", &cache);
        assert!(
            columns.contains(&("abc".to_owned(), Origin::Derived)),
            "{columns:?}"
        );

        let commands = origins_at("", "wher", &cache);
        assert!(!commands.is_empty());
        assert!(
            commands.iter().all(|(_, origin)| *origin == Origin::Live),
            "{commands:?}"
        );
    }

    #[test]
    fn a_cell_path_column_keeps_its_type_as_dim_text_and_nothing_else_is_tagged() {
        let columns = of_kinds(
            &[("name", "string"), ("size", "filesize")],
            vec![SuggestionKind::CellPath, SuggestionKind::CellPath],
        );
        // The type follows the name, as in a signature; a sample after it is the hint line's.
        let rows = panel().render(&view(&columns, None));
        assert_eq!(rows[1], "│ name  string   │");
        assert_eq!(rows[2], "│ size  filesize │");

        // A command, a directory and an int say nothing beside their names: their colour does.
        let others = of_kinds(
            &[("ls", ""), ("src", ""), ("309", "")],
            vec![
                SuggestionKind::Command(CommandType::Builtin, None),
                SuggestionKind::Directory,
                SuggestionKind::Value(Type::Int),
            ],
        );
        let rows = panel().render(&view(&others, None));
        assert_eq!(rows[1], "│ ls     │");
        assert_eq!(rows[3], "│ 309    │");
    }

    #[test]
    fn a_command_a_directory_and_an_int_take_the_style_the_config_gives_them() {
        let colors = [("shape_internalcall", "red"), ("shape_int", "blue")];
        let config = Config {
            color_config: colors
                .iter()
                .map(|(key, color)| ((*key).to_owned(), Value::test_string(*color)))
                .collect(),
            ..Config::default()
        };
        let kinds = vec![
            SuggestionKind::Command(CommandType::Builtin, None),
            SuggestionKind::Directory,
            SuggestionKind::Value(Type::Int),
        ];
        let items = of_kinds(&[("ls", ""), ("src", ""), ("309", "")], kinds);
        let mut suggestions = items.items.to_vec();
        // A path comes with the style `LS_COLORS` gave it.
        let directory = Style::new().fg(Color::Yellow).bold();
        suggestions[1].style = Some(directory);
        let items = Completions::new(suggestions).with_data(Details(vec![
            Detail {
                kind: Some(SuggestionKind::Command(CommandType::Builtin, None)),
                ..Detail::default()
            },
            Detail {
                kind: Some(SuggestionKind::Directory),
                ..Detail::default()
            },
            Detail {
                kind: Some(SuggestionKind::Value(Type::Int)),
                ..Detail::default()
            },
        ]));

        let mut panel = NuPanel::new(&Arc::new(config), Style::new());
        let rows = panel.render(&View {
            use_ansi_coloring: true,
            ..view(&items, None)
        });

        let paint = |style: Style, text: &str| style.paint(text).to_string();
        assert!(
            rows[1].contains(&paint(Style::new().fg(Color::Red), "l")),
            "{:?}",
            rows[1]
        );
        assert!(rows[2].contains(&paint(directory, "s")), "{:?}", rows[2]);
        assert!(
            rows[3].contains(&paint(Style::new().fg(Color::Blue), "3")),
            "{:?}",
            rows[3]
        );

        // The selected row is one bar in the selected style, whatever it is.
        let rows = panel.render(&View {
            use_ansi_coloring: true,
            ..view(&items, Some(0))
        });
        assert!(
            rows[1].contains(&paint(panel.style.selected, "l")),
            "{:?}",
            rows[1]
        );
    }

    #[test]
    fn the_matched_characters_stay_underlined_over_the_colour() {
        let mut suggestions = plain(&[("ls", "")]).items.to_vec();
        suggestions[0].match_indices = Some(vec![0]);
        let items = Completions::new(suggestions).with_data(Details(vec![Detail {
            kind: Some(SuggestionKind::Command(CommandType::External, None)),
            ..Detail::default()
        }]));
        let external = get_shape_color("shape_external", &Config::default());

        let rows = panel().render(&View {
            use_ansi_coloring: true,
            ..view(&items, None)
        });

        assert!(rows[1].contains(&external.underline().paint("l").to_string()));
        assert!(rows[1].contains(&external.paint("s").to_string()));
    }

    #[test]
    fn a_correction_reads_as_what_was_typed_and_what_was_meant() {
        let completions =
            Completions::new(plain(&[("cargo", "")]).items.clone()).with_data(Details(vec![
                Detail {
                    kind: Some(SuggestionKind::Command(CommandType::External, None)),
                    fixes: Some("crgo".to_owned()),
                    ..Detail::default()
                },
            ]));
        let rows = panel().render(&view(&completions, None));
        assert!(
            rows.iter().any(|row| row.contains("crgo → cargo")),
            "{rows:#?}"
        );
    }

    #[test]
    fn subcommands_of_one_command_name_it_once_in_the_top_edge() {
        let completions = of_kinds(
            &[("config", ""), ("cargo check", ""), ("cargo clean", "")],
            vec![SuggestionKind::Command(CommandType::External, None); 3],
        );
        let rows = panel().render(&view(&completions, None));
        assert!(rows[0].contains("cargo"), "{rows:#?}");
        assert!(rows.iter().any(|row| row.contains("│ check")), "{rows:#?}");
        assert!(
            !rows[1..].iter().any(|row| row.contains("cargo")),
            "{rows:#?}"
        );
    }

    /// Renders `completions` as the engine does: from the offset the last render left, which is
    /// the start of the window the panel then reports.
    fn scrolled(
        panel: &mut NuPanel,
        completions: &Completions,
        offset: &mut usize,
        selected: usize,
        scrolloff: usize,
    ) -> Vec<String> {
        let rows = panel.render(&View {
            list_offset: *offset,
            list_scrolloff: scrolloff,
            ..view(completions, Some(selected))
        });
        *offset = panel.list_window().map_or(0, |window| window.start);
        rows
    }

    #[test]
    fn the_list_window_moves_only_when_the_selection_comes_near_its_edge() {
        let names: Vec<String> = (0..20).map(|n| format!("item{n:02}")).collect();
        let pairs: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "")).collect();
        let completions = plain(&pairs);
        let mut panel = panel();
        let mut offset = 0;
        // Eight rows less the frame: six items, and with no margin a window stays until the
        // selection leaves it.
        let rows = scrolled(&mut panel, &completions, &mut offset, 10, 0);
        assert!(rows.iter().any(|row| row.contains("item10")), "{rows:#?}");
        assert_eq!(panel.list_window(), Some(5..11));
        let rows = scrolled(&mut panel, &completions, &mut offset, 9, 0);
        assert!(rows.iter().any(|row| row.contains("item05")), "{rows:#?}");
        let rows = scrolled(&mut panel, &completions, &mut offset, 2, 0);
        assert!(rows.iter().any(|row| row.contains("item02")), "{rows:#?}");
        assert!(!rows.iter().any(|row| row.contains("item10")), "{rows:#?}");

        // With a margin it goes ahead of the selection, and holds still inside it.
        let mut offset = 0;
        scrolled(&mut panel, &completions, &mut offset, 3, 2);
        assert_eq!(panel.list_window(), Some(0..6));
        scrolled(&mut panel, &completions, &mut offset, 4, 2);
        assert_eq!(
            panel.list_window(),
            Some(1..7),
            "two rows are left under it"
        );
        scrolled(&mut panel, &completions, &mut offset, 3, 2);
        assert_eq!(
            panel.list_window(),
            Some(1..7),
            "and it holds still going up"
        );
        scrolled(&mut panel, &completions, &mut offset, 2, 2);
        assert_eq!(panel.list_window(), Some(0..6));
        scrolled(&mut panel, &completions, &mut offset, 19, 2);
        assert_eq!(panel.list_window(), Some(14..20), "at the end of the list");
    }

    #[test]
    fn the_list_hits_the_items_of_the_window_it_drew_from_the_offset_it_was_given() {
        let names: Vec<String> = (0..20).map(|n| format!("item{n:02}")).collect();
        let pairs: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "")).collect();
        let completions = plain(&pairs);
        let mut panel = panel();
        let rows = panel.render(&View {
            list_offset: 8,
            list_scrolloff: 0,
            ..view(&completions, None)
        });
        assert_eq!(panel.list_window(), Some(8..14));
        for (row, text) in rows.iter().enumerate().skip(1).take(6) {
            let shown = 8 + row - 1;
            assert!(text.contains(&format!("item{shown:02}")), "{text}");
            assert_eq!(
                panel.hit_at(u16::try_from(row).expect("fits"), 3),
                Some(Hit::Item(shown))
            );
        }
        // The offset is held back when the answer got shorter, and nothing is drawn with no room.
        panel.render(&View {
            list_offset: 100,
            ..view(&completions, None)
        });
        assert_eq!(panel.list_window(), Some(14..20));
        panel.render(&View {
            rows: 0,
            ..view(&completions, None)
        });
        assert_eq!(panel.list_window(), None);
    }

    #[test]
    fn the_hint_is_the_selected_ones_description_and_nothing_before_that() {
        let items = plain(&[
            ("checkout", "switch branches\nand more"),
            ("cherry", "find"),
        ]);
        let mut panel = panel();
        let hint = |panel: &mut NuPanel, view: &View<'_>| {
            panel.hint(view).map(nu_utils::strip_ansi_string_unlikely)
        };
        assert_eq!(
            hint(&mut panel, &view(&items, Some(1))).as_deref(),
            Some("  find")
        );
        assert_eq!(
            hint(&mut panel, &view(&items, Some(0))).as_deref(),
            Some("  switch branches")
        );
        // With nothing selected the first one's description is not the hint.
        assert_eq!(hint(&mut panel, &view(&items, None)), None);
        let bare = plain(&[("a", "")]);
        assert_eq!(hint(&mut panel, &view(&bare, Some(0))), None);

        // What the completer has to say is, while there is nothing selected.
        let said = Completions::new(items.items.clone()).with_message("no matches in this repo");
        assert_eq!(
            hint(&mut panel, &view(&said, None)).as_deref(),
            Some("  no matches in this repo")
        );

        // A command says what it takes before what it is for.
        let detail = Detail {
            usage: Some("first {flags} (rows)".into()),
            ..Detail::default()
        };
        let command = Completions::new(plain(&[("first", "Return the first rows.")]).items.clone())
            .with_data(Details(vec![detail]));
        assert_eq!(
            hint(&mut panel, &view(&command, Some(0))).as_deref(),
            Some("  first {flags} (rows)  Return the first rows.")
        );
    }

    #[test]
    fn the_hint_is_in_italics_in_the_status_line_style() {
        let items = plain(&[("a", "about")]);
        let dim = Style::new().fg(Color::Fixed(67));
        let mut panel = NuPanel::new(&Arc::new(Config::default()), dim);
        assert_eq!(
            panel.hint(&view(&items, Some(0))),
            Some(dim.italic().paint("  about").to_string())
        );
    }

    #[test]
    fn a_description_that_repeats_the_cell_path_type_is_not_a_hint() {
        let items = of_kinds(&[("name", "string")], vec![SuggestionKind::CellPath]);
        assert_eq!(panel().hint(&view(&items, Some(0))), None);
    }

    /// A variable's description is its type: it belongs beside the name, as a
    /// signature writes it, not in the hint line under the list.
    #[test]
    fn a_variable_type_is_beside_it_and_not_a_hint() {
        let items = of_kinds(&[("$rows", "list<string>")], vec![SuggestionKind::Variable]);
        assert_eq!(panel().hint(&view(&items, Some(0))), None);
        let rows = panel().render(&view(&items, Some(0)));
        assert!(
            rows.iter().any(|row| row.contains("list<string>")),
            "{rows:?}"
        );
    }

    #[test]
    fn the_preview_flows_out_of_the_list_in_one_frame() {
        let items = plain(&[("alpha", ""), ("beta", ""), ("gamma", "")]);
        let at = |preview: &Preview| {
            panel().render(&View {
                anchor: 4,
                preview: Some(preview),
                ..view(&items, Some(0))
            })
        };

        // Shorter than the list: its bottom edge leaves the list's right one at `├`.
        assert_eq!(
            at(&lines(&["one", "two"])),
            [
                "    ╭────────┬─────╮",
                "    │ alpha  │ one │",
                "    │ beta   │ two │",
                "    │ gamma  ├─────╯",
                "    ╰────────╯",
            ]
        );
        // The same height: the bottom edges are one.
        assert_eq!(
            at(&lines(&["one", "two", "tre"])),
            [
                "    ╭────────┬─────╮",
                "    │ alpha  │ one │",
                "    │ beta   │ two │",
                "    │ gamma  │ tre │",
                "    ╰────────┴─────╯",
            ]
        );
        // Taller: the list's bottom edge ends at `┤`, and the preview goes on under it.
        assert_eq!(
            at(&lines(&["1", "2", "3", "4", "5"])),
            [
                "    ╭────────┬───╮",
                "    │ alpha  │ 1 │",
                "    │ beta   │ 2 │",
                "    │ gamma  │ 3 │",
                "    ╰────────┤ 4 │",
                "             │ 5 │",
                "             ╰───╯",
            ]
        );
    }

    #[test]
    fn a_scrolled_preview_says_how_far_in_its_top_edge() {
        let items = plain(&[("alpha", ""), ("beta", "")]);
        let rows: Vec<String> = (0..10).map(|row| format!("r{row}")).collect();
        let preview = Preview::from(rows);
        let mut panel = panel();
        let drawn = panel.render(&View {
            preview: Some(&preview),
            preview_offset: 2,
            ..view(&items, Some(0))
        });
        assert_eq!(
            drawn,
            [
                "╭────────┬─ ↑ 2 above ╮",
                "│ alpha  │ r2         │",
                "│ beta   │ r3         │",
                "╰────────┤ r4         │",
                "         │ r5         │",
                "         │ r6         │",
                "         │ ↓ 3 below  │",
                "         ╰────────────╯",
            ]
        );
        // A click is on the row of the preview it shows, however far it is scrolled.
        assert_eq!(panel.hit_at(1, 12), Some(Hit::Preview(2)));
        assert_eq!(panel.hit_at(4, 12), Some(Hit::Preview(5)));
        assert_eq!(panel.hit_at(5, 12), Some(Hit::Preview(6)));
        // The row that counts what is below is none of them, nor is the edge that counts above.
        assert_eq!(panel.hit_at(6, 12), Some(Hit::Frame));
        assert_eq!(panel.hit_at(0, 12), Some(Hit::Frame));
        assert_eq!(panel.preview_window(), Some(2..7));
    }

    #[test]
    fn a_click_on_a_scrolled_unfolded_preview_is_the_row_of_the_rows_it_shows_unfolded() {
        let items = plain(&[("alpha", ""), ("beta", "")]);
        let preview = folded(&["a", "b", "c", "d"], &["e", "f", "g", "h"], "4 more");
        let mut panel = panel();
        // Unfolded, the rows the preview shows are all eight, and the label is in the edge.
        let drawn = panel.render(&View {
            preview: Some(&preview),
            unfolded: true,
            preview_offset: 3,
            list_rows: 4,
            rows: 6,
            ..view(&items, Some(0))
        });
        assert!(drawn[1].contains(" d "), "{drawn:#?}");
        assert_eq!(panel.hit_at(1, 12), Some(Hit::Preview(3)));
        assert_eq!(panel.hit_at(2, 12), Some(Hit::Preview(4)));
        // The label is in the bottom edge, which folds it.
        let last = u16::try_from(drawn.len() - 1).expect("fits");
        assert_eq!(panel.hit_at(last, 12), Some(Hit::Fold));
    }

    #[test]
    fn the_wheel_has_a_region_everywhere_on_the_panel() {
        let items = plain(&[("alpha", ""), ("beta", "")]);
        let rows: Vec<String> = (0..10).map(|row| format!("r{row}")).collect();
        let preview = Preview::from(rows);
        let mut panel = panel();
        panel.render(&View {
            preview: Some(&preview),
            ..view(&items, Some(0))
        });
        // Beside the list: the list is columns 0 to 9, whose last is the edge both share.
        let at = |panel: &NuPanel, row, column| panel.region_at(row, column);
        assert_eq!(at(&panel, 1, 2), Some(Region::List));
        assert_eq!(
            at(&panel, 0, 4),
            Some(Region::List),
            "the top edge of the list"
        );
        assert_eq!(at(&panel, 3, 4), Some(Region::List), "its bottom edge");
        assert_eq!(at(&panel, 2, 9), Some(Region::List), "the edge they share");
        assert_eq!(
            at(&panel, 5, 2),
            Some(Region::List),
            "blank, under the list"
        );
        for row in 0..8 {
            assert_eq!(at(&panel, row, 10), Some(Region::Preview), "row {row}");
            assert_eq!(at(&panel, row, 21), Some(Region::Preview), "its side");
        }
        assert_eq!(at(&panel, 0, 14), Some(Region::Preview), "its top edge");
        assert_eq!(at(&panel, 7, 14), Some(Region::Preview), "its bottom edge");
        assert_eq!(at(&panel, 3, 40), Some(Region::Preview), "blank, past it");
        // What the wheel is over need not be what a click would hit.
        assert_eq!(panel.hit_at(0, 14), Some(Hit::Frame));
        assert_eq!(panel.hit_at(3, 40), None);

        // Under the list, on a screen too narrow for both: from the preview's top edge down.
        panel.render(&View {
            width: 20,
            preview: Some(&preview),
            ..view(&items, Some(0))
        });
        assert_eq!(
            at(&panel, 3, 5),
            Some(Region::List),
            "the list's bottom edge"
        );
        assert_eq!(
            at(&panel, 4, 5),
            Some(Region::Preview),
            "the preview's top edge"
        );
        assert_eq!(at(&panel, 6, 19), Some(Region::Preview));

        // Alone, it is all of the panel; with no preview, the list is.
        let none = Completions::default();
        panel.render(&View {
            preview: Some(&preview),
            ..view(&none, None)
        });
        assert_eq!(at(&panel, 0, 0), Some(Region::Preview));
        assert_eq!(at(&panel, 3, 50), Some(Region::Preview));
        panel.render(&view(&items, Some(0)));
        assert_eq!(at(&panel, 2, 3), Some(Region::List));
        assert_eq!(at(&panel, 2, 40), Some(Region::List));
        // A strip is the list.
        panel.render(&View {
            rows: 1,
            list_rows: 1,
            ..view(&items, Some(0))
        });
        assert_eq!(at(&panel, 0, 3), Some(Region::List));
    }

    #[test]
    fn the_list_moves_left_for_the_preview_and_the_fold_label_is_in_its_edge() {
        let items = plain(&[("alpha", ""), ("beta", "")]);
        let preview = folded(&["one"], &["two"], "1 more example");
        let at = |unfolded, anchor| {
            panel().render(&View {
                anchor,
                width: 50,
                preview: Some(&preview),
                unfolded,
                ..view(&items, Some(0))
            })
        };

        assert_eq!(
            at(false, 30),
            [
                "                   ╭────────┬───────────────────╮",
                "                   │ alpha  │ one               │",
                "                   │ beta   ├ ▸ 1 more example ─╯",
                "                   ╰────────╯",
            ]
        );
        assert_eq!(
            at(true, 0),
            [
                "╭────────┬─────╮",
                "│ alpha  │ one │",
                "│ beta   │ two │",
                "╰────────┴─ ▾ ─╯",
            ]
        );
    }

    #[test]
    fn the_preview_is_under_the_list_only_on_a_screen_too_narrow_for_both() {
        let items = plain(&[("alpha", ""), ("beta", "")]);
        let preview = lines(&["one", "two"]);

        let rows = panel().render(&View {
            anchor: 2,
            width: 30,
            preview: Some(&preview),
            ..view(&items, Some(0))
        });

        assert_eq!(rows[3], "  ╰────────╯");
        assert_eq!(rows[4], "  ╭─────╮");
        assert_eq!(rows[5], "  │ one │");
    }

    #[test]
    fn the_preview_is_asked_for_the_room_the_list_leaves_it() {
        let items = plain(&[("alpha", ""), ("beta", "")]);
        let mut panel = panel();
        // The list is 10 columns and shares its right edge with the preview.
        let mut asked = |width, anchor| {
            panel.preview_room(&View {
                width,
                anchor,
                ..view(&items, None)
            })
        };
        // The last column of the screen stays empty.
        assert_eq!(asked(80, 0), 70);
        assert_eq!(asked(60, 0), 50);
        // The same wherever the word is: the list moves left rather than the preview shrinking.
        assert_eq!(asked(60, 40), 50);
        // Too narrow for both: the whole width, for the preview to go under.
        assert_eq!(asked(30, 0), 29);
    }

    #[test]
    fn a_click_lands_on_what_was_drawn_there() {
        let items = plain(&[("alpha", ""), ("beta", "")]);
        let preview = folded(&["one", "two"], &["three"], "1 more");
        let mut panel = panel();
        let rows = panel.render(&View {
            anchor: 4,
            preview: Some(&preview),
            ..view(&items, None)
        });
        // Rows: 0 is the top edge, 1 and 2 are the first two, 3 the bottom edge of both.
        assert_eq!(rows.len(), 4, "{rows:#?}");
        assert_eq!(panel.item_at(2, 6), Some(1));
        assert_eq!(panel.hit_at(1, 6), Some(Hit::Item(0)));
        assert_eq!(panel.hit_at(0, 6), Some(Hit::Frame), "the frame's edge");
        assert_eq!(panel.hit_at(2, 4), Some(Hit::Frame), "its side");
        assert_eq!(panel.hit_at(1, 16), Some(Hit::Preview(0)));
        assert_eq!(panel.hit_at(2, 16), Some(Hit::Preview(1)));
        assert_eq!(panel.hit_at(3, 16), Some(Hit::Fold));
        assert_eq!(panel.hit_at(1, 1), None, "left of the frame");
        assert_eq!(panel.hit_at(2, 50), None, "right of it");
        assert_eq!(panel.hit_at(4, 6), None, "below it");
        assert_eq!(panel.item_at(1, 16), None, "a preview row is no item");
    }

    #[test]
    fn a_list_scrolled_to_the_selection_hits_the_items_it_shows() {
        let items = plain(&[("a", ""), ("b", ""), ("c", ""), ("d", ""), ("e", "")]);
        let mut panel = panel();
        panel.render(&View {
            rows: 4,
            list_rows: 4,
            ..view(&items, Some(4))
        });
        assert_eq!(panel.item_at(1, 2), Some(3));
        assert_eq!(panel.item_at(2, 2), Some(4));
    }

    #[test]
    fn without_room_for_the_frame_it_is_a_strip() {
        let items = plain(&[("a", ""), ("b", "")]);
        let rows = panel().render(&View {
            rows: 2,
            list_rows: 2,
            ..view(&items, None)
        });
        assert_eq!(rows, [" a  b "]);
    }

    #[test]
    fn a_long_value_loses_its_middle_and_keeps_its_highlight_on_both_sides() {
        let value = "origin/feature/a-very-long-branch-name-for-testing-JIRA-12345";
        // The first four, the `f` of `feature`, and the last three characters matched.
        let matched: Vec<usize> = [0, 1, 2, 3, 7]
            .into_iter()
            .chain(value.len() - 3..value.len())
            .collect();
        let item = Suggestion {
            value: value.to_owned(),
            match_indices: Some(matched),
            ..Suggestion::default()
        };
        let matched_style = Style::new().underline();
        let (drawn, cols) = highlighted(&item, 24, Some((Style::new(), matched_style)));

        assert_eq!(cols, 24);
        let plain = nu_utils::strip_ansi_string_unlikely(drawn.clone());
        assert_eq!(plain, "origin/featu…-JIRA-12345");
        // The underlined characters are the matched ones that survived: the start, and the end.
        let underlined: String = drawn
            .split("\u{1b}[4m")
            .skip(1)
            .filter_map(|piece| piece.chars().next())
            .collect();
        assert_eq!(underlined, "origf345");
    }

    mod props {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            /// Whatever the anchor, values, selection and preview, the rows fit the view, and
            /// the list starts at the anchor when it fits there.
            #[test]
            fn rows_fit_the_view(
                values in prop::collection::vec("[a-z😀 ]{0,30}", 1..14),
                anchor in 0u16..80,
                width in 1u16..70,
                rows in 0u16..12,
                selected in prop::option::of(0usize..14),
                preview in prop::option::of(prop::collection::vec("[a-z]{1,40}", 1..20)),
                more in prop::collection::vec("[a-z]{1,40}", 0..20),
                unfolded in any::<bool>(),
            ) {
                let preview = preview.map(|rows| Preview {
                    rows,
                    more,
                    summary: "some more of what there is to see".into(),
                    ..Preview::default()
                });
                let values: Vec<(&str, &str)> = values.iter().map(|v| (v.as_str(), "")).collect();
                let items = plain(&values);
                let selected = selected.filter(|&s| s < values.len());
                let mut panel = panel();
                let drawn = panel.render(&View {
                    anchor,
                    width,
                    rows,
                    list_rows: rows.min(8),
                    preview: preview.as_ref(),
                    unfolded,
                    ..view(&items, selected)
                });
                prop_assert!(drawn.len() <= usize::from(rows));
                for row in &drawn {
                    prop_assert!(string_width(row) <= usize::from(width), "{row:?} wider than {width}");
                }
                // The list starts at the anchor when it fits there, the last column left empty,
                // and moves left only for a preview flowing out of it.
                let listed = usize::from(panel.placed.list.width);
                if listed > 0 && usize::from(anchor) + listed < usize::from(width) {
                    let top = &drawn[0];
                    let at = string_width(&top[..top.find('╭').unwrap_or_default()]);
                    if panel.placed.preview.is_some() {
                        prop_assert!(at <= usize::from(anchor));
                    } else {
                        prop_assert_eq!(at, usize::from(anchor));
                    }
                }
            }
        }
    }
}
