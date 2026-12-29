mod table_widget;

use self::table_widget::{TableWidget, TableWidgetState};
use super::super::{
    config::ExploreConfig,
    nu_common::{NuSpan, NuText, base_value, collect_input, lscolorize},
    pager::{
        Frame, Transition, ViewInfo,
        report::{Report, Severity},
    },
};
use super::{
    ElementInfo, Layout, View, ViewConfig,
    binary::report_row_position,
    cursor::{CursorMoveHandler, Position, WindowCursor2D},
    util::{make_styled_string, nu_style_to_tui},
};
use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent};
use nu_color_config::{StyleComputer, TextStyle};
use nu_protocol::{
    Config, Record, Value,
    engine::{EngineState, Stack},
};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    widgets::{Block, StatefulWidget},
};

pub use self::table_widget::Orientation;

#[derive(Debug, Clone)]
pub struct RecordView {
    layer_stack: Vec<RecordLayer>,
    mode: UIMode,
    orientation: Orientation,
    cfg: ExploreConfig,
    auto_tail: bool, // Track if tail mode is active for auto-scroll
    previous_row_count: usize,
    page_size: usize,
}

impl RecordView {
    pub fn new(columns: Vec<String>, records: Vec<Vec<Value>>, cfg: ExploreConfig) -> Self {
        let row_count = records.len();
        Self {
            layer_stack: vec![RecordLayer::new(columns, records)],
            mode: UIMode::View,
            orientation: Orientation::Top,
            cfg,
            auto_tail: true, // Enable auto-tail by default
            previous_row_count: row_count,
            page_size: 0,
        }
    }

    pub fn tail(&mut self, width: u16, height: u16) {
        let page_size =
            estimate_page_size(Rect::new(0, 0, width, height), self.cfg.table.show_header);
        tail_data(self, page_size as usize);
        self.auto_tail = true; // Enable auto-tail mode
    }

    pub fn transpose(&mut self) {
        let layer = self.get_top_layer_mut();
        transpose_table(layer);

        layer.reset_cursor();
    }

    pub fn get_top_layer(&self) -> &RecordLayer {
        self.layer_stack
            .last()
            .expect("we guarantee that 1 entry is always in a list")
    }

    pub fn get_top_layer_mut(&mut self) -> &mut RecordLayer {
        self.layer_stack
            .last_mut()
            .expect("we guarantee that 1 entry is always in a list")
    }

    pub fn set_top_layer_orientation(&mut self, orientation: Orientation) {
        let layer = self.get_top_layer_mut();
        layer.orientation = orientation;
        layer.reset_cursor();
    }

    /// Show the only row of the top layer as a record: vertically, and returned as one.
    pub fn show_as_record(&mut self) {
        self.mark_as_record();
        self.set_top_layer_orientation(Orientation::Left);
    }

    /// Return the only row of the top layer as a record rather than as a table with one row.
    pub fn mark_as_record(&mut self) {
        self.get_top_layer_mut().is_record = true;
    }

    /// Get the current position of the cursor in the table as a whole
    pub fn get_cursor_position(&self) -> Position {
        let layer = self.get_top_layer();
        layer.cursor.position()
    }

    /// Get the current position of the cursor in the window being shown
    pub fn get_cursor_position_in_window(&self) -> Position {
        let layer = self.get_top_layer();
        layer.cursor.window_relative_position()
    }

    /// Get the origin of the window being shown. (0,0), top left corner.
    pub fn get_window_origin(&self) -> Position {
        let layer = self.get_top_layer();
        layer.cursor.window_origin()
    }

    pub fn set_cursor_mode(&mut self) {
        self.mode = UIMode::Cursor;
    }

    pub fn set_view_mode(&mut self) {
        self.mode = UIMode::View;
    }

    /// Returns the value at the current cursor cell, or `None` if the layer is
    /// empty or the cursor is out of bounds.
    pub fn try_get_current_value(&self) -> Option<&Value> {
        let Position { row, column } = self.get_cursor_position();
        let layer = self.get_top_layer();

        let (row, column) = match layer.orientation {
            Orientation::Top => (row, column),
            Orientation::Left => (column, row),
        };

        layer.record_values.get(row).and_then(|r| r.get(column))
    }

    fn create_table_widget<'a>(&'a mut self, cfg: ViewConfig<'a>) -> TableWidget<'a> {
        let style = self.cfg.table;
        let style_computer = cfg.style_computer;
        let Position { row, column } = self.get_window_origin();

        let layer = self.get_top_layer_mut();
        if layer.record_text.is_none() {
            let mut data =
                convert_records_to_string(&layer.record_values, cfg.nu_config, cfg.style_computer);
            lscolorize(&layer.column_names, &mut data, cfg.cwd, cfg.lscolors);

            layer.record_text = Some(data);
        }

        let headers = &layer.column_names;
        let data = layer.record_text.as_ref().expect("always ok");

        TableWidget::new(
            headers,
            data,
            style_computer,
            row,
            column,
            style,
            layer.orientation,
        )
    }

    /// Move the window to a search result, along each axis only if the result isn't in view yet.
    fn scroll_to(&mut self, target: SearchTarget, area: Rect, cfg: ViewConfig<'_>) {
        // Start with the row: the width of the columns depends on the rows in view.
        if let Some(row) = target.row {
            let first = self.get_window_origin().row;
            let count = self.measure(area, cfg).count_rows;
            if !(first..first + count).contains(&row) {
                let cursor = &mut self.get_top_layer_mut().cursor;
                cursor.y.set_window_start_position(row);
            }
        }

        if let Some(column) = target.column
            && !self.is_column_in_view(target.row, column, area, cfg)
        {
            // A result right of the view moves it only as far as needed, so that the columns on the
            // left stay if they fit.
            let origin = self.get_window_origin().column;
            let mut start = column;
            while start > origin + 1 {
                self.set_window_column(start - 1);
                if !self.is_column_in_view(target.row, column, area, cfg) {
                    break;
                }
                start -= 1;
            }
            self.set_window_column(start);
        }
    }

    fn set_window_column(&mut self, column: usize) {
        let cursor = &mut self.get_top_layer_mut().cursor;
        cursor.x.set_window_start_position(column);
    }

    /// Check that a cell is in view with its whole text. Without a row, it is a header.
    fn is_column_in_view(
        &mut self,
        row: Option<usize>,
        column: usize,
        area: Rect,
        cfg: ViewConfig<'_>,
    ) -> bool {
        let origin = self.get_window_origin();
        let mut state = self.measure(area, cfg);
        if !(origin.column..origin.column + state.count_columns).contains(&column) {
            return false;
        }

        let show_header = self.cfg.table.show_header;
        let layer = self.get_top_layer();
        let column_in_window = column - origin.column;
        let (shown, text) = match (row, layer.orientation) {
            (None, _) if !show_header => return true,
            (None, _) => (
                state
                    .layout
                    .data
                    .get(column_in_window * (state.count_rows + 1)),
                layer.column_names.get(column),
            ),
            (Some(row), orientation) => {
                let (record, field) = match orientation {
                    Orientation::Top => (row, column),
                    Orientation::Left => (column, row),
                };
                let shown = get_element_info(
                    &mut state.layout,
                    row.saturating_sub(origin.row),
                    column_in_window,
                    state.count_rows,
                    orientation,
                    show_header,
                );
                let text = layer
                    .record_text
                    .as_ref()
                    .and_then(|data| data.get(record)?.get(field))
                    .map(|(text, _)| text);
                (shown, text)
            }
        };

        // A table with the headers on top draws a line break in a cell as a space.
        let flat = |text: &String| text.replace('\n', " ");
        shown.map(|info| flat(&info.text)) == text.map(flat)
    }

    /// Lay out the table without showing it, to find out what fits into the area.
    fn measure(&mut self, area: Rect, cfg: ViewConfig<'_>) -> TableWidgetState {
        let mut state = TableWidgetState::default();
        let table = self.create_table_widget(cfg);
        table.render(area, &mut Buffer::empty(area), &mut state);
        state
    }

    fn update_cursors(&mut self, rows: usize, columns: usize) {
        match self.get_top_layer().orientation {
            Orientation::Top => {
                let _ = self
                    .get_top_layer_mut()
                    .cursor
                    .set_window_size(rows, columns);
            }

            Orientation::Left => {
                let _ = self
                    .get_top_layer_mut()
                    .cursor
                    .set_window_size(rows, columns);
            }
        }
    }

    fn create_records_report(&self) -> Report {
        let layer = self.get_top_layer();
        let covered_percent = report_row_position(layer.cursor);
        let cursor = report_cursor_position(self.mode, layer.cursor);
        let message = layer.name.clone().unwrap_or_default();
        // note: maybe came up with a better short names? E/V/N?
        let mode = match self.mode {
            UIMode::Cursor => String::from("EDIT"),
            UIMode::View => String::from("VIEW"),
        };

        Report::new(message, Severity::Info, mode, cursor, covered_percent)
    }
}

impl View for RecordView {
    fn draw(&mut self, f: &mut Frame, area: Rect, cfg: ViewConfig<'_>, layout: &mut Layout) {
        let search_target = self.get_top_layer_mut().search_target.take();
        if let Some(target) = search_target {
            self.scroll_to(target, area, cfg);
        }

        let mut table_layout = TableWidgetState::default();
        let table = self.create_table_widget(cfg);
        f.render_stateful_widget(table, area, &mut table_layout);

        *layout = table_layout.layout;

        self.update_cursors(table_layout.count_rows, table_layout.count_columns);
        if let Some(target) = search_target {
            // Select the result, so that Enter opens it
            let cursor = &mut self.get_top_layer_mut().cursor;
            for (cursor, position) in [(&mut cursor.y, target.row), (&mut cursor.x, target.column)]
            {
                if let Some(position) = position {
                    let offset = position.saturating_sub(cursor.window_starts_at());
                    cursor.window.set_position(offset);
                }
            }
        }

        // Update page_size
        self.page_size = estimate_page_size(area, self.cfg.table.show_header) as usize;

        // Check for new rows and handle auto-tail
        let current_row_count = self.get_top_layer().record_values.len();
        if current_row_count > self.previous_row_count {
            // Invalidate record_text to force redraw
            self.get_top_layer_mut().record_text = None;
            // If auto_tail, scroll to bottom
            if self.auto_tail {
                let page_size = self.page_size;
                if current_row_count > page_size {
                    self.get_top_layer_mut()
                        .cursor
                        .set_window_start_position(current_row_count - page_size, 0);
                }
            }
        }
        self.previous_row_count = current_row_count;

        if self.mode == UIMode::Cursor {
            let Position { row, column } = self.get_cursor_position_in_window();
            let info = get_element_info(
                layout,
                row,
                column,
                table_layout.count_rows,
                self.get_top_layer().orientation,
                self.cfg.table.show_header,
            );

            if let Some(info) = info {
                highlight_selected_cell(f, info.clone(), &self.cfg);
            }
        }
    }

    fn handle_input(
        &mut self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        _layout: &Layout,
        info: &mut ViewInfo,
        key: KeyEvent,
    ) -> Transition {
        if key.code == KeyCode::PageUp {
            let page_size = self.page_size;
            let current_row = self.get_top_layer().cursor.window_origin().row;
            let new_row = current_row.saturating_sub(page_size);
            let layer = self.get_top_layer_mut();
            layer
                .cursor
                .set_window_start_position(new_row, layer.cursor.window_origin().column);
            let report = self.create_records_report();
            info.status = Some(report);
            return Transition::Ok;
        }
        if key.code == KeyCode::PageDown {
            let page_size = self.page_size;
            let current_row = self.get_top_layer().cursor.window_origin().row;
            let row_count = self.get_top_layer().record_values.len();
            let max_row = row_count.saturating_sub(page_size);
            let new_row = (current_row + page_size).min(max_row);
            let layer = self.get_top_layer_mut();
            layer
                .cursor
                .set_window_start_position(new_row, layer.cursor.window_origin().column);
            let report = self.create_records_report();
            info.status = Some(report);
            return Transition::Ok;
        }
        match self.handle_input_key(&key) {
            Ok((transition, ..)) => {
                if matches!(&transition, Transition::Ok | Transition::Cmd { .. }) {
                    let report = self.create_records_report();
                    info.status = Some(report);
                }

                transition
            }
            Err(e) => {
                log::error!("Error handling input in RecordView: {e}");
                let report = Report::message(e.to_string(), Severity::Err);
                info.status = Some(report);
                Transition::None
            }
        }
    }

    fn collect_data(&self) -> Vec<NuText> {
        let layer = self.get_top_layer();
        let mut texts = Vec::new();

        // Add headers
        for name in &layer.column_names {
            texts.push((name.clone(), TextStyle::default()));
        }

        // Add data
        for row in &layer.record_values {
            for value in row {
                let text = value.to_abbreviated_string(&Config::default());
                let text = strip_string(&text);
                texts.push((text, TextStyle::default()));
            }
        }

        texts
    }

    fn show_data(&mut self, pos: usize) -> bool {
        let layer = self.get_top_layer_mut();
        let num_headers = layer.column_names.len();

        let (record, field) = if pos < num_headers {
            (None, pos)
        } else {
            let mut field = pos - num_headers;
            let record = layer.record_values.iter().position(|cells| {
                let found = field < cells.len();
                if !found {
                    field -= cells.len();
                }
                found
            });
            if record.is_none() {
                return false;
            }
            (record, field)
        };

        // What is in view is only known when drawing, so the window moves there if it has to.
        layer.search_target = Some(match layer.orientation {
            Orientation::Top => SearchTarget {
                row: record,
                column: Some(field),
            },
            Orientation::Left => SearchTarget {
                row: Some(field),
                column: record,
            },
        });

        true
    }

    fn update(&mut self, _info: &mut ViewInfo) -> bool {
        false
    }

    fn exit(&mut self) -> Option<Value> {
        Some(build_last_value(self))
    }
}

fn build_last_value(v: &RecordView) -> Value {
    if v.mode == UIMode::Cursor
        && let Some(value) = v.try_get_current_value()
    {
        value.clone()
    } else if v.get_top_layer().holds_record() {
        build_table_as_record(v)
    } else {
        build_table_as_list(v)
    }
}

fn build_table_as_list(v: &RecordView) -> Value {
    let layer = v.get_top_layer();

    let vals = layer
        .record_values
        .iter()
        .map(|vals| {
            let record = layer
                .column_names
                .iter()
                .cloned()
                .zip(vals.iter().cloned())
                .collect();
            Value::record(record, NuSpan::unknown())
        })
        .collect();

    Value::list(vals, NuSpan::unknown())
}

fn build_table_as_record(v: &RecordView) -> Value {
    let layer = v.get_top_layer();

    let mut record = Record::new();
    if let Some(row) = layer.record_values.first() {
        record = layer
            .column_names
            .iter()
            .cloned()
            .zip(row.iter().cloned())
            .collect();
    }

    Value::record(record, NuSpan::unknown())
}

fn get_element_info(
    layout: &mut Layout,
    row: usize,
    column: usize,
    count_rows: usize,
    orientation: Orientation,
    with_head: bool,
) -> Option<&ElementInfo> {
    let with_head = with_head as usize;
    let index = match orientation {
        Orientation::Top => column * (count_rows + with_head) + row + with_head,
        Orientation::Left => (column + with_head) * count_rows + row,
    };

    layout.data.get(index)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum UIMode {
    Cursor,
    View,
}

#[derive(Debug, Clone)]
pub struct RecordLayer {
    pub column_names: Vec<String>,
    // These are the raw records in the current layer. The sole reason we keep this around is so we can return the original value
    // if it's being peeked. Otherwise we could accept an iterator over it.
    // or if it could be Cloneable we could do that anyway;
    // cause it would keep memory footprint lower while keep everything working
    // (yee would make return O(n); we would need to traverse iterator once again; but maybe worth it)
    pub record_values: Vec<Vec<Value>>,
    // This is the text representation of the record values (the actual text that will be displayed to users).
    // It's an Option because we need configuration to set it and we (currently) don't have access to configuration when things are created.
    pub record_text: Option<Vec<Vec<NuText>>>,
    orientation: Orientation,
    name: Option<String>,
    was_transposed: bool,
    // Whether the only row is a record. A table can have a single row too.
    is_record: bool,
    pub cursor: WindowCursor2D,
    // The search result to bring into view on the next draw.
    search_target: Option<SearchTarget>,
}

/// A cell that was found by a search, in the coordinates of the cursor.
///
/// A header is always in view along one axis, so that one is `None`.
#[derive(Debug, Clone, Copy)]
struct SearchTarget {
    row: Option<usize>,
    column: Option<usize>,
}

impl RecordLayer {
    fn new(columns: Vec<String>, records: Vec<Vec<Value>>) -> Self {
        // TODO: refactor so this is fallible and returns a Result instead of panicking
        let cursor =
            WindowCursor2D::new(records.len(), columns.len()).expect("Failed to create cursor");

        let column_names = columns.iter().map(|s| strip_string(s)).collect();

        Self {
            column_names,
            record_values: records,
            record_text: None,
            cursor,
            orientation: Orientation::Top,
            name: None,
            was_transposed: false,
            is_record: false,
            search_target: None,
        }
    }

    /// Transposing turns the fields of a record into the rows of a table.
    fn holds_record(&self) -> bool {
        self.is_record && !self.was_transposed
    }

    fn set_name(&mut self, name: impl Into<String>) {
        self.name = Some(name.into());
    }

    fn count_rows(&self) -> usize {
        match self.orientation {
            Orientation::Top => self.record_values.len(),
            Orientation::Left => self.column_names.len(),
        }
    }

    fn count_columns(&self) -> usize {
        match self.orientation {
            Orientation::Top => self.column_names.len(),
            Orientation::Left => self.record_values.len(),
        }
    }

    fn get_column_header(&self) -> Option<String> {
        let col = self.cursor.column();
        self.column_names.get(col).map(|header| header.to_string())
    }

    fn reset_cursor(&mut self) {
        self.search_target = None;
        // TODO: refactor so this is fallible and returns a Result instead of panicking
        self.cursor = WindowCursor2D::new(self.count_rows(), self.count_columns())
            .expect("Failed to create cursor");
    }
}

impl CursorMoveHandler for RecordView {
    fn get_cursor(&mut self) -> &mut WindowCursor2D {
        &mut self.get_top_layer_mut().cursor
    }
    fn handle_enter(&mut self) -> Result<Transition> {
        match self.mode {
            UIMode::View => {
                let layer = self.get_top_layer();
                if layer.record_values.is_empty() || layer.column_names.is_empty() {
                    return Ok(Transition::None);
                }

                self.set_cursor_mode();
            }
            UIMode::Cursor => {
                let Some(value) = self.try_get_current_value() else {
                    return Ok(Transition::None);
                };

                // ...but it only makes sense to drill down into a few types of values
                if !matches!(
                    value,
                    Value::Record { .. } | Value::List { .. } | Value::Custom { .. }
                ) {
                    return Ok(Transition::None);
                }

                let value = base_value(value.clone())?;
                let is_record = matches!(value, Value::Record { .. });
                let next_layer = create_layer(value)?;
                push_layer(self, next_layer);

                if is_record {
                    self.show_as_record();
                } else {
                    self.set_top_layer_orientation(self.orientation);
                }
            }
        }

        Ok(Transition::Ok)
    }
    fn handle_esc(&mut self) -> Transition {
        match self.mode {
            UIMode::View => {
                if self.layer_stack.len() > 1 {
                    self.layer_stack.pop();
                    self.mode = UIMode::Cursor;
                } else {
                    return Transition::Exit;
                }
            }
            UIMode::Cursor => self.set_view_mode(),
        }
        Transition::Ok
    }
    fn handle_expand(&mut self) -> Transition {
        Transition::Cmd(String::from("expand"))
    }
    fn handle_transpose(&mut self) -> Transition {
        match self.mode {
            UIMode::View => {
                self.transpose();

                Transition::Ok
            }
            _ => Transition::None,
        }
    }
    // for these, copy standard CursorMoveHandler for UIMode::View, but use special handling for UIMode::Cursor
    // NOTE: https://stackoverflow.com/a/31462293/2016290 says there's plans for Rust to allow calling super functions,
    // but not yet, and since they're all one line, it seems simpler to copy than make a lot of helper functions
    fn handle_left(&mut self) {
        match self.mode {
            UIMode::View => self.get_top_layer_mut().cursor.prev_column_i(),
            _ => self.get_top_layer_mut().cursor.prev_column(),
        }
    }
    fn handle_right(&mut self) {
        match self.mode {
            UIMode::View => self.get_top_layer_mut().cursor.next_column_i(),
            _ => self.get_top_layer_mut().cursor.next_column(),
        }
    }
    fn handle_up(&mut self) {
        match self.mode {
            UIMode::View => self.get_top_layer_mut().cursor.prev_row_i(),
            _ => self.get_top_layer_mut().cursor.prev_row(),
        }
    }
    fn handle_down(&mut self) {
        match self.mode {
            UIMode::View => self.get_top_layer_mut().cursor.next_row_i(),
            _ => self.get_top_layer_mut().cursor.next_row(),
        }
    }
}

fn create_layer(value: Value) -> Result<RecordLayer> {
    let (columns, values) = collect_input(value)?;
    if columns.is_empty() {
        return Err(anyhow::anyhow!("Nothing to explore in empty collections!"));
    }
    Ok(RecordLayer::new(columns, values))
}

fn push_layer(view: &mut RecordView, mut next_layer: RecordLayer) {
    let layer = view.get_top_layer();
    let header = layer.get_column_header();

    if let Some(header) = header {
        next_layer.set_name(header);
    }

    view.layer_stack.push(next_layer);
    view.auto_tail = false;
    view.previous_row_count = view.get_top_layer().record_values.len();
}

fn estimate_page_size(area: Rect, show_head: bool) -> u16 {
    let mut available_height = area.height;
    available_height -= 3; // status_bar

    if show_head {
        available_height -= 3; // head
    }

    available_height
}

/// scroll to the end of the data
fn tail_data(state: &mut RecordView, page_size: usize) {
    let layer = state.get_top_layer_mut();
    let count_rows = layer.record_values.len();
    if count_rows > page_size {
        layer
            .cursor
            .set_window_start_position(count_rows - page_size, 0);
    }
}

fn convert_records_to_string(
    records: &[Vec<Value>],
    cfg: &Config,
    style_computer: &StyleComputer,
) -> Vec<Vec<NuText>> {
    records
        .iter()
        .map(|row| {
            row.iter()
                .map(|value| {
                    let text = value.clone().to_abbreviated_string(cfg);
                    let text = strip_string(&text);
                    let float_precision = cfg.float_format_precision();

                    make_styled_string(style_computer, text, Some(value), float_precision)
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>()
}

fn highlight_selected_cell(f: &mut Frame, info: ElementInfo, cfg: &ExploreConfig) {
    let cell_style = cfg.selected_cell;
    let highlight_block = Block::default().style(nu_style_to_tui(cell_style));
    let area = Rect::new(info.area.x, info.area.y, info.area.width, 1);
    f.render_widget(highlight_block.clone(), area)
}

fn report_cursor_position(mode: UIMode, cursor: WindowCursor2D) -> String {
    if mode == UIMode::Cursor {
        let Position { row, column } = cursor.position();
        format!("{row},{column}")
    } else {
        let Position { row, column } = cursor.window_origin();
        format!("{row},{column}")
    }
}

fn transpose_table(layer: &mut RecordLayer) {
    if layer.was_transposed {
        transpose_from(layer);
    } else {
        transpose_to(layer);
    }

    layer.was_transposed = !layer.was_transposed;
}

fn transpose_from(layer: &mut RecordLayer) {
    let count_rows = layer.record_values.len();
    let count_columns = layer.column_names.len();

    // Extract the original column names from the first column
    let headers = pop_first_column(&mut layer.record_values);
    let headers = headers
        .into_iter()
        .map(|value| match value {
            Value::String { val, .. } => val,
            _ => unreachable!("must never happen"),
        })
        .collect();

    let data = _transpose_table(&layer.record_values, count_rows, count_columns - 1);

    layer.record_values = data;
    layer.column_names = headers;
    // Invalidate the text cache so it gets regenerated with the new structure
    layer.record_text = None;
}

fn pop_first_column<T>(values: &mut [Vec<T>]) -> Vec<T>
where
    T: Default + Clone,
{
    let mut data = vec![T::default(); values.len()];
    for (row, values) in values.iter_mut().enumerate() {
        data[row] = values.remove(0);
    }

    data
}

fn transpose_to(layer: &mut RecordLayer) {
    let count_rows = layer.record_values.len();
    let count_columns = layer.column_names.len();

    let mut data = _transpose_table(&layer.record_values, count_rows, count_columns);
    for (column, column_name) in layer.column_names.iter().enumerate() {
        let value = Value::string(column_name, NuSpan::unknown());
        data[column].insert(0, value);
    }

    layer.record_values = data;
    layer.column_names = (1..=count_rows + 1).map(|i| i.to_string()).collect();
    // Invalidate the text cache so it gets regenerated with the new structure
    layer.record_text = None;
}

fn _transpose_table<T>(values: &[Vec<T>], count_rows: usize, count_columns: usize) -> Vec<Vec<T>>
where
    T: Clone + Default,
{
    let mut data = vec![vec![T::default(); count_rows]; count_columns];
    for (row, values) in values.iter().enumerate() {
        for (column, value) in values.iter().enumerate() {
            data[column][row].clone_from(value);
        }
    }

    data
}

fn strip_string(text: &str) -> String {
    String::from_utf8(strip_ansi_escapes::strip(text))
        .map_err(|_| ())
        .unwrap_or_else(|_| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{CustomValue, ShellError, Value, record, span::Span};
    use serde::{Deserialize, Serialize};

    // Helper to create a simple test Value::Record
    fn create_test_record() -> Value {
        let mut record = nu_protocol::Record::new();
        record.insert(
            "name".to_string(),
            Value::string("sample", Span::test_data()),
        );
        record.insert("value".to_string(), Value::int(42, Span::test_data()));
        Value::record(record, Span::test_data())
    }

    // Helper to create a simple test Value::List
    fn create_test_list() -> Value {
        let items = vec![
            Value::string("item1", Span::test_data()),
            Value::string("item2", Span::test_data()),
        ];
        Value::list(items, Span::test_data())
    }

    #[test]
    fn get_element_info_without_head_starts_at_first_cell() {
        let mut layout = Layout::default();
        for text in ["a1", "a2", "a3", "b1", "b2", "b3"] {
            layout.data.push(ElementInfo::new(text, 0, 0, 2, 1));
        }
        assert_eq!(
            get_element_info(&mut layout, 0, 0, 3, Orientation::Top, false)
                .map(|e| e.text.as_str()),
            Some("a1")
        );
        assert_eq!(
            get_element_info(&mut layout, 2, 1, 3, Orientation::Top, false)
                .map(|e| e.text.as_str()),
            Some("b3")
        );
    }

    #[test]
    fn test_create_layer_empty_collection() {
        // Test with empty record
        let empty_record = Value::record(nu_protocol::Record::new(), Span::test_data());
        let result = create_layer(empty_record);
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Nothing to explore in empty collections!"
        );

        // Test with empty list
        let empty_list = Value::list(vec![], Span::test_data());
        let result = create_layer(empty_list);
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Nothing to explore in empty collections!"
        );
    }

    #[test]
    fn test_create_layer_valid_record() {
        let record = create_test_record();
        let result = create_layer(record);
        assert!(result.is_ok());

        let layer = result.unwrap();
        assert_eq!(layer.column_names, vec!["name", "value"]);
        assert_eq!(layer.record_values.len(), 1);
        assert_eq!(layer.record_values[0].len(), 2);
    }

    #[test]
    fn test_create_layer_valid_list() {
        let list = create_test_list();
        let result = create_layer(list);
        assert!(result.is_ok());

        let layer = result.unwrap();
        assert_eq!(layer.column_names, vec![""]);
        assert_eq!(layer.record_values.len(), 2);
        assert_eq!(layer.record_values[0].len(), 1);
    }

    #[test]
    fn test_transpose_table() {
        // Create a simple 2x3 table
        let mut layer = RecordLayer::new(
            vec!["col1".to_string(), "col2".to_string(), "col3".to_string()],
            vec![
                vec![
                    Value::string("r1c1", Span::test_data()),
                    Value::string("r1c2", Span::test_data()),
                    Value::string("r1c3", Span::test_data()),
                ],
                vec![
                    Value::string("r2c1", Span::test_data()),
                    Value::string("r2c2", Span::test_data()),
                    Value::string("r2c3", Span::test_data()),
                ],
            ],
        );

        // Before transpose
        assert_eq!(layer.count_rows(), 2);
        assert_eq!(layer.count_columns(), 3);
        assert!(!layer.was_transposed);

        // After transpose
        transpose_table(&mut layer);
        assert_eq!(layer.count_rows(), 3);
        assert_eq!(layer.count_columns(), 3); // Now includes header row
        assert!(layer.was_transposed);

        // After transpose back
        transpose_table(&mut layer);
        assert_eq!(layer.count_rows(), 2);
        assert_eq!(layer.count_columns(), 3);
        assert!(!layer.was_transposed);
    }

    /// A custom value that holds a record, like an opened SQLite database.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct CustomRecord;

    #[typetag::serde(name = "nu_explore::tests::CustomRecord")]
    impl CustomValue for CustomRecord {
        fn clone_value(&self, span: Span) -> Value {
            Value::custom(Box::new(self.clone()), span)
        }
        fn type_name(&self) -> String {
            "CustomRecord".into()
        }
        fn to_base_value(&self, _: Span) -> Result<Value, ShellError> {
            Ok(create_test_record())
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn as_mut_any(&mut self) -> &mut dyn std::any::Any {
            self
        }
    }

    fn custom_record() -> Value {
        Value::test_custom_value(Box::new(CustomRecord))
    }

    /// Opens a value the way the pager does.
    fn view_of(value: &Value) -> RecordView {
        let value = base_value(value.clone()).unwrap();
        let (columns, records) = collect_input(value.clone()).unwrap();
        let mut view = RecordView::new(columns, records, ExploreConfig::default());
        if matches!(value, Value::Record { .. }) {
            view.show_as_record();
        }
        view
    }

    fn table_of(rows: usize) -> Value {
        Value::test_list(vec![create_test_record(); rows])
    }

    #[test]
    fn exit_returns_the_value_that_was_opened() {
        let one_field = Value::test_record(record! { "a" => Value::test_int(1) });

        for value in [one_field, create_test_record(), table_of(1), table_of(2)] {
            assert_eq!(view_of(&value).exit(), Some(value));
        }
    }

    #[test]
    fn exit_returns_the_nested_value_that_was_entered() {
        for nested in [create_test_record(), table_of(1), table_of(2)] {
            let mut view = view_of(&Value::test_record(record! { "nested" => nested.clone() }));
            view.set_cursor_mode();
            view.handle_enter().unwrap();
            view.set_view_mode();

            assert_eq!(view.exit(), Some(nested));
        }
    }

    #[test]
    fn exit_returns_a_custom_value_as_the_record_it_holds() {
        assert_eq!(view_of(&custom_record()).exit(), Some(create_test_record()));

        let mut view = view_of(&Value::test_record(record! { "nested" => custom_record() }));
        view.set_cursor_mode();
        view.handle_enter().unwrap();
        view.set_view_mode();
        assert_eq!(view.exit(), Some(create_test_record()));
    }

    #[test]
    fn exit_returns_a_transposed_record_as_a_table() {
        let record = create_test_record();
        let mut view = view_of(&record);

        view.transpose();
        let rows = view.exit().unwrap().into_list().unwrap();
        assert_eq!(rows.len(), 2);

        view.transpose();
        assert_eq!(view.exit(), Some(record));
    }

    /// Draws the view and returns the first row and column in view.
    fn draw(view: &mut RecordView, width: u16, height: u16) -> (usize, usize) {
        let engine_state = EngineState::new();
        let stack = Stack::new();
        let style_computer = StyleComputer::new(&engine_state, &stack, Default::default());
        let nu_config = Config::default();
        let explore_config = ExploreConfig::default();
        let lscolors = Default::default();
        let cfg = ViewConfig::new(&nu_config, &explore_config, &style_computer, &lscolors, "");

        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| view.draw(f, f.area(), cfg, &mut Layout::default()))
            .unwrap();

        let Position { row, column } = view.get_window_origin();
        (row, column)
    }

    /// Shows the first cell with the given text, like a search does.
    fn search(view: &mut RecordView, text: &str) {
        let data = view.collect_data();
        let pos = data.iter().position(|(cell, _)| cell == text).unwrap();
        assert!(view.show_data(pos));
    }

    fn cell(row: usize, column: usize) -> String {
        format!("cell-{row}-{column}")
    }

    /// 20 rows with 10 columns, of which 4 rows and 3 columns fit into 40x7.
    fn grid() -> RecordView {
        let columns = (0..10).map(|column| format!("col{column}")).collect();
        let records = (0..20)
            .map(|row| {
                (0..10)
                    .map(|column| Value::test_string(cell(row, column)))
                    .collect()
            })
            .collect();
        let mut cfg = ExploreConfig::default();
        cfg.table.show_header = true;
        RecordView::new(columns, records, cfg)
    }

    #[test]
    fn search_only_moves_the_window_for_results_out_of_view() {
        let mut view = grid();
        assert_eq!(draw(&mut view, 40, 7), (0, 0));

        for (text, origin) in [
            (cell(2, 1), (0, 0)),
            ("col1".into(), (0, 0)),
            // Only down, only right, then both
            (cell(8, 1), (8, 0)),
            (cell(9, 6), (8, 3)),
            (cell(1, 0), (1, 0)),
            // Headers stay in view when scrolling down
            ("col7".into(), (1, 4)),
        ] {
            search(&mut view, &text);
            assert_eq!(draw(&mut view, 40, 7), origin, "{text}");
        }
    }

    #[test]
    fn search_selects_the_result() {
        let mut view = grid();
        view.set_cursor_mode();
        draw(&mut view, 40, 7);

        for text in [cell(2, 1), cell(8, 1), cell(9, 6)] {
            search(&mut view, &text);
            draw(&mut view, 40, 7);
            assert_eq!(
                view.try_get_current_value(),
                Some(&Value::test_string(text))
            );
        }
    }

    #[test]
    fn search_moves_the_window_to_a_cut_off_result() {
        let long = "x".repeat(30);
        let mut view = view_of(&Value::test_list(vec![Value::test_record(record! {
            "a" => Value::test_string("y".repeat(20)),
            "b" => Value::test_string(&long),
            "c" => Value::test_int(1),
        })]));
        draw(&mut view, 40, 7);

        search(&mut view, &long);
        assert_eq!(draw(&mut view, 40, 7), (0, 1));
    }

    #[test]
    fn search_finds_a_cell_with_a_line_break_in_view() {
        let mut view = view_of(&Value::test_list(vec![Value::test_record(record! {
            "a" => Value::test_string("aaaa"),
            "b" => Value::test_string("line1\nline2"),
        })]));
        draw(&mut view, 40, 7);

        search(&mut view, "line1\nline2");
        assert_eq!(draw(&mut view, 40, 7), (0, 0));
    }

    #[test]
    fn search_in_a_record_moves_to_the_field() {
        let record = (0..20)
            .map(|i| (format!("field{i}"), Value::test_string(format!("value{i}"))))
            .collect();
        let mut view = view_of(&Value::test_record(record));
        draw(&mut view, 40, 7);

        for (text, origin) in [("value3", 0), ("value12", 12), ("field13", 12)] {
            search(&mut view, text);
            assert_eq!(draw(&mut view, 40, 7), (origin, 0), "{text}");
        }
    }

    #[test]
    fn test_estimate_page_size() {
        // Test with header
        let area = Rect::new(0, 0, 80, 24);
        assert_eq!(estimate_page_size(area, true), 18); // 24 - 3 (status bar) - 3 (header) = 18

        // Test without header
        assert_eq!(estimate_page_size(area, false), 21); // 24 - 3 (status bar) = 21
    }

    #[test]
    fn report_row_position_clamps_cursor_past_last_row() {
        let mut cursor = WindowCursor2D::new(10, 1).unwrap();
        cursor.set_window_size(3, 1).unwrap();

        // Move the cursor to the last row of the 3-row window, then scroll the
        // window to the last possible start. The absolute cursor row is now
        // past the row limit.
        cursor.next_row();
        cursor.next_row();
        cursor.set_window_start_position(cursor.row_limit(), 0);
        assert!(cursor.row() > cursor.row_limit());

        assert_eq!(report_row_position(cursor), "All");
    }

    #[test]
    fn empty_record_view_refuses_cursor_mode_and_exits_safely() {
        let cases = [
            (
                "empty list",
                view_of(&Value::test_list(vec![])),
                Value::test_list(vec![]),
            ),
            (
                "empty record",
                view_of(&Value::test_record(Record::new())),
                Value::test_record(Record::new()),
            ),
            (
                "nothing",
                view_of(&Value::test_nothing()),
                Value::test_list(vec![]),
            ),
            (
                "empty string",
                view_of(&Value::test_string("")),
                Value::test_list(vec![]),
            ),
            (
                "no columns",
                RecordView::new(vec![], vec![vec![]], ExploreConfig::default()),
                Value::test_list(vec![Value::test_record(Record::new())]),
            ),
        ];

        for (label, mut view, expected_exit) in cases {
            assert!(
                matches!(view.handle_enter().unwrap(), Transition::None),
                "{label}: handle_enter should refuse empty layer"
            );
            assert_eq!(
                view.mode,
                UIMode::View,
                "{label}: should remain in View mode"
            );
            assert_eq!(view.try_get_current_value(), None, "{label}");
            assert_eq!(view.exit(), Some(expected_exit.clone()), "{label}");

            // Even if cursor mode is forced directly, handle_enter and exit must not panic.
            view.set_cursor_mode();
            assert!(
                matches!(view.handle_enter().unwrap(), Transition::None),
                "{label}: cursor-mode handle_enter should be a no-op on empty layer"
            );
            assert_eq!(view.exit(), Some(expected_exit), "{label}");
        }
    }
}
