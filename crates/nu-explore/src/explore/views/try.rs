use super::super::{
    config::ExploreConfig,
    nu_common::{base_pipeline, byte_index, collect_pipeline, run_command_with_value},
    pager::{Frame, Transition, ViewInfo, edit_line_key, report::Report},
};
use super::{Layout, View, ViewConfig, record::RecordView, util::nu_style_to_tui};
use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nu_protocol::{
    EditBindings, PipelineData, Value,
    engine::{EngineState, Stack},
};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub struct TryView {
    input: Value,
    command: String,
    /// Cursor position as a character index in `command` (`0..=command.chars().count()`).
    cursor_pos: usize,
    /// First visible character index when `command` is wider than the input area.
    scroll_offset: usize,
    immediate: bool,
    table: Option<RecordView>,
    view_mode: bool,
    border_color: Style,
    config: ExploreConfig,
}

impl TryView {
    pub fn new(input: Value, config: ExploreConfig) -> Self {
        Self {
            input,
            table: None,
            immediate: config.try_reactive,
            border_color: nu_style_to_tui(config.table.separator_style),
            view_mode: false,
            command: String::new(),
            cursor_pos: 0,
            scroll_offset: 0,
            config,
        }
    }

    pub fn init(&mut self, command: String) {
        self.cursor_pos = command.chars().count();
        self.scroll_offset = 0;
        self.command = command;
    }

    pub fn try_run(&mut self, engine_state: &EngineState, stack: &mut Stack) -> Result<()> {
        let view = run_command(
            &self.command,
            &self.input,
            engine_state,
            stack,
            &self.config,
        )?;
        self.table = Some(view);
        Ok(())
    }

    fn run_and_report(
        &mut self,
        engine_state: &EngineState,
        stack: &mut Stack,
        info: &mut ViewInfo,
    ) {
        match self.try_run(engine_state, stack) {
            Ok(_) => info.report = Some(Report::default()),
            Err(err) => info.report = Some(Report::error(format!("Error: {err}"))),
        }
    }

    /// Compute the visible slice of `self.command` and the cursor's display-column
    /// offset within it, updating `self.scroll_offset` so the cursor stays in view.
    fn visible_command(&mut self, max_width: usize) -> (&str, u16) {
        if self.cursor_pos < self.scroll_offset {
            self.scroll_offset = self.cursor_pos;
        }

        let cursor_byte = byte_index(&self.command, self.cursor_pos);
        let mut start_byte = byte_index(&self.command, self.scroll_offset);

        // Cells the cursor needs: the character under it, or one free cell at the end.
        let cursor_cells = self.command[cursor_byte..]
            .chars()
            .next()
            .and_then(|c| c.width())
            .unwrap_or(1)
            .max(1);

        // Scroll right until the cursor and the character under it fit.
        while self.scroll_offset < self.cursor_pos
            && self.command[start_byte..cursor_byte].width() + cursor_cells > max_width
        {
            let Some(c) = self.command[start_byte..].chars().next() else {
                break;
            };
            start_byte += c.len_utf8();
            self.scroll_offset += 1;
        }

        // Pull the window back left when deletions leave spare space at the end.
        while self.scroll_offset > 0 {
            let prev_byte = byte_index(&self.command, self.scroll_offset - 1);
            if self.command[prev_byte..].width() < max_width {
                self.scroll_offset -= 1;
                start_byte = prev_byte;
            } else {
                break;
            }
        }

        let visible_tail = &self.command[start_byte..];
        // Measure whole prefixes, like the loops above, so emoji sequences count as drawn.
        let end_offset = visible_tail
            .char_indices()
            .map(|(i, c)| i + c.len_utf8())
            .take_while(|&end| visible_tail[..end].width() <= max_width)
            .last()
            .unwrap_or(0);

        let visible = &visible_tail[..end_offset];
        let cursor_col = self.command[start_byte..cursor_byte].width() as u16;
        (visible, cursor_col)
    }
}

impl View for TryView {
    fn draw(&mut self, f: &mut Frame, area: Rect, cfg: ViewConfig<'_>, layout: &mut Layout) {
        let border_color = self.border_color;

        // Calculate areas with better proportions
        let cmd_height: u16 = 3;
        let margin: u16 = 1;

        // Command input area at the top
        let cmd_area = Rect::new(
            area.x + margin,
            area.y,
            area.width.saturating_sub(margin * 2),
            cmd_height,
        );

        // Results area below
        let table_area = Rect::new(
            area.x + margin,
            area.y + cmd_height,
            area.width.saturating_sub(margin * 2),
            area.height.saturating_sub(cmd_height),
        );

        // Draw command input block with rounded corners
        let cmd_block = if self.view_mode {
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(border_color)
                .title(Line::from(vec![
                    Span::styled(" ", Style::default()),
                    Span::styled("Command", border_color),
                    Span::styled(" ", Style::default()),
                ]))
        } else {
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(border_color.add_modifier(Modifier::BOLD))
                .title(Line::from(vec![
                    Span::styled(" ", Style::default()),
                    Span::styled("Command", border_color.add_modifier(Modifier::BOLD)),
                    Span::styled(" ▸ ", border_color.add_modifier(Modifier::BOLD)),
                ]))
        };

        f.render_widget(cmd_block, cmd_area);

        // Render the command input text
        let cmd_input_area = Rect::new(
            cmd_area.x + 2,
            cmd_area.y + 1,
            cmd_area.width.saturating_sub(4),
            1,
        );

        let prompt = "❯ ";
        let prompt_width = prompt.width() as u16;
        let max_cmd_len = cmd_input_area.width.saturating_sub(prompt_width);
        let (display_input, cursor_offset) = self.visible_command(max_cmd_len as usize);

        let cmd_line = Line::from(vec![
            Span::styled(prompt, border_color.add_modifier(Modifier::BOLD)),
            Span::raw(display_input),
        ]);
        let cmd_input = Paragraph::new(cmd_line);
        f.render_widget(cmd_input, cmd_input_area);

        // Position cursor at current editing position when in command mode
        if !self.view_mode && max_cmd_len > 0 {
            let cursor_x = cmd_input_area.x + prompt_width + cursor_offset;
            let cursor_x_max = cmd_input_area.x + cmd_input_area.width.saturating_sub(1);
            if cursor_x <= cursor_x_max {
                f.set_cursor_position((cursor_x, cmd_input_area.y));
            }
        }

        // Draw results block with rounded corners
        let table_block = if self.view_mode {
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(border_color.add_modifier(Modifier::BOLD))
                .title(Line::from(vec![
                    Span::styled(" ", Style::default()),
                    Span::styled("Results", border_color.add_modifier(Modifier::BOLD)),
                    Span::styled(" ◂ ", border_color.add_modifier(Modifier::BOLD)),
                ]))
        } else {
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(border_color)
                .title(Line::from(vec![
                    Span::styled(" ", Style::default()),
                    Span::styled("Results", border_color),
                    Span::styled(" ", Style::default()),
                ]))
        };

        f.render_widget(table_block, table_area);

        // Render the table inside the results block
        if let Some(table) = &mut self.table {
            let inner_area = Rect::new(
                table_area.x + 1,
                table_area.y + 1,
                table_area.width.saturating_sub(2),
                table_area.height.saturating_sub(2),
            );

            if inner_area.width > 0 && inner_area.height > 0 {
                table.draw(f, inner_area, cfg, layout);
            }
        } else {
            // Show hint when no results yet
            let hint_area = Rect::new(
                table_area.x + 2,
                table_area.y + 1,
                table_area.width.saturating_sub(4),
                1,
            );
            let hint = Paragraph::new(Line::from(vec![
                Span::styled(
                    "Type a command and press ",
                    Style::default().add_modifier(Modifier::DIM),
                ),
                Span::styled("Enter", border_color),
                Span::styled(
                    " to see results",
                    Style::default().add_modifier(Modifier::DIM),
                ),
            ]));
            f.render_widget(hint, hint_area);
        }
    }

    fn handle_input(
        &mut self,
        engine_state: &EngineState,
        stack: &mut Stack,
        layout: &Layout,
        info: &mut ViewInfo,
        key: KeyEvent,
    ) -> Transition {
        if self.view_mode {
            let table = self
                .table
                .as_mut()
                .expect("we know that we have a table cause of a flag");

            let was_at_the_top = table.get_cursor_position().row == 0;

            if was_at_the_top && matches!(key.code, KeyCode::Up | KeyCode::PageUp) {
                self.view_mode = false;
                return Transition::Ok;
            }

            if let KeyCode::Tab = key.code {
                self.view_mode = false;
                return Transition::Ok;
            }

            let result = table.handle_input(engine_state, stack, layout, info, key);

            return match result {
                Transition::Ok => Transition::Ok,
                Transition::Cmd(cmd) => Transition::Cmd(cmd),
                Transition::Exit => {
                    self.view_mode = false;
                    Transition::Ok
                }
                Transition::None => Transition::None,
            };
        }

        let is_emacs = stack.get_config(engine_state).edit_mode == EditBindings::Emacs;

        match (key.code, is_emacs && key.modifiers == KeyModifiers::CONTROL) {
            (KeyCode::Esc, _) => Transition::Exit,
            (KeyCode::Down | KeyCode::Tab, _) => {
                if self.table.is_some() {
                    self.view_mode = true;
                }

                Transition::Ok
            }
            (KeyCode::Enter, _) | (KeyCode::Char('j'), true) => {
                self.run_and_report(engine_state, stack, info);

                Transition::Ok
            }
            _ => match edit_line_key(&mut self.command, &mut self.cursor_pos, &key, is_emacs) {
                Some(edited) => {
                    if edited && self.immediate {
                        self.run_and_report(engine_state, stack, info);
                    }
                    Transition::Ok
                }
                None => Transition::None,
            },
        }
    }

    fn exit(&mut self) -> Option<Value> {
        self.table.as_mut().and_then(|v| v.exit())
    }

    fn collect_data(&self) -> Vec<super::super::nu_common::NuText> {
        self.table
            .as_ref()
            .map_or_else(Vec::new, |v| v.collect_data())
    }

    fn show_data(&mut self, i: usize) -> bool {
        self.table.as_mut().is_some_and(|v| v.show_data(i))
    }
}

fn run_command(
    command: &str,
    input: &Value,
    engine_state: &EngineState,
    stack: &mut Stack,
    config: &ExploreConfig,
) -> Result<RecordView> {
    let pipeline = base_pipeline(run_command_with_value(command, input, engine_state, stack)?)?;

    let is_record = matches!(pipeline, PipelineData::Value(Value::Record { .. }, ..));
    // Collected into one row with the output and the exit code.
    let is_byte_stream = matches!(pipeline, PipelineData::ByteStream(..));

    let (columns, values) = collect_pipeline(pipeline)?;

    let mut view = RecordView::new(columns, values, config.clone());
    if is_record {
        view.show_as_record();
    } else if is_byte_stream {
        view.mark_as_record();
    }

    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_color_config::StyleComputer;
    use nu_protocol::{Config, record};
    use ratatui::{Terminal, backend::TestBackend};
    use rstest::rstest;

    struct TryHarness {
        engine_state: EngineState,
        stack: Stack,
        info: ViewInfo,
        view: TryView,
    }

    impl TryHarness {
        fn new(config: ExploreConfig) -> Self {
            Self::with_input(Value::test_nothing(), config)
        }

        fn with_input(input: Value, config: ExploreConfig) -> Self {
            Self {
                engine_state: EngineState::new(),
                stack: Stack::new(),
                info: ViewInfo::default(),
                view: TryView::new(input, config),
            }
        }

        fn set_edit_mode(&mut self, edit_mode: EditBindings) {
            self.engine_state.set_config(Config {
                edit_mode,
                ..Default::default()
            });
        }

        fn press(&mut self, code: KeyCode) -> Transition {
            self.press_with(code, KeyModifiers::NONE)
        }

        fn press_with(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Transition {
            self.view.handle_input(
                &self.engine_state,
                &mut self.stack,
                &Layout::default(),
                &mut self.info,
                KeyEvent::new(code, modifiers),
            )
        }

        fn type_str(&mut self, s: &str) {
            for c in s.chars() {
                self.press(KeyCode::Char(c));
            }
        }
    }

    fn draw_try(
        view: &mut TryView,
        width: u16,
        height: u16,
    ) -> (String, ratatui::layout::Position) {
        let engine_state = EngineState::new();
        let stack = Stack::new();
        let style_computer = StyleComputer::new(&engine_state, &stack, Default::default());
        let nu_config = Config::default();
        let explore_config = ExploreConfig::default();
        let lscolors = Default::default();
        let cfg = ViewConfig::new(&nu_config, &explore_config, &style_computer, &lscolors, "");

        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| view.draw(f, f.area(), cfg, &mut Layout::default()))
            .unwrap();

        let cursor = terminal.get_cursor_position().unwrap();
        let buf = terminal.backend().buffer();
        let row: String = (0..width)
            .map(|x| buf.cell((x, 1)).map_or(" ", |c| c.symbol()))
            .collect();
        (row, cursor)
    }

    #[test]
    fn cursor_navigation_and_inline_editing() {
        let mut h = TryHarness::new(ExploreConfig::default());

        h.type_str("filter ()");
        assert_eq!(h.view.command, "filter ()");
        assert_eq!(h.view.cursor_pos, 9);

        // Move left inside the parentheses and insert text
        h.press(KeyCode::Left);
        assert_eq!(h.view.cursor_pos, 8);
        h.press(KeyCode::Char('x'));
        assert_eq!(h.view.command, "filter (x)");
        assert_eq!(h.view.cursor_pos, 9);

        // Backspace deletes character before cursor
        h.press(KeyCode::Backspace);
        assert_eq!(h.view.command, "filter ()");
        assert_eq!(h.view.cursor_pos, 8);

        // Delete removes character at cursor
        h.press(KeyCode::Delete);
        assert_eq!(h.view.command, "filter (");
        assert_eq!(h.view.cursor_pos, 8);

        // Home/End and boundary clamping
        h.press(KeyCode::Home);
        assert_eq!(h.view.cursor_pos, 0);
        h.press(KeyCode::Left);
        h.press(KeyCode::Backspace);
        assert_eq!(h.view.command, "filter (");
        assert_eq!(h.view.cursor_pos, 0);

        h.press(KeyCode::End);
        assert_eq!(h.view.cursor_pos, 8);
        h.press(KeyCode::Right);
        h.press(KeyCode::Delete);
        assert_eq!(h.view.command, "filter (");
        assert_eq!(h.view.cursor_pos, 8);
    }

    #[test]
    fn multibyte_and_wide_char_editing() {
        let mut h = TryHarness::new(ExploreConfig::default());

        h.type_str("éx");
        h.press(KeyCode::Left);
        h.press(KeyCode::Char('界'));
        assert_eq!(h.view.command, "é界x");
        assert_eq!(h.view.cursor_pos, 2);

        h.press(KeyCode::Left);
        h.press(KeyCode::Delete);
        assert_eq!(h.view.command, "éx");
        assert_eq!(h.view.cursor_pos, 1);

        h.press(KeyCode::Backspace);
        assert_eq!(h.view.command, "x");
        assert_eq!(h.view.cursor_pos, 0);
    }

    #[test]
    fn reactive_mode_runs_on_inline_edit_not_cursor_move() {
        let mut h = TryHarness::new(ExploreConfig {
            try_reactive: true,
            ..Default::default()
        });
        h.view.init("ab".to_string());

        // Moving the cursor alone should not trigger command execution
        h.press(KeyCode::Left);
        assert!(h.info.report.is_none());

        // Deleting in the middle in reactive mode triggers evaluation
        h.press(KeyCode::Delete);
        assert_eq!(h.view.command, "a");
        assert!(h.info.report.is_some());
    }

    #[test]
    fn draw_positions_cursor_and_scrolls_long_command() {
        let mut view = TryView::new(Value::test_nothing(), ExploreConfig::default());
        // Total width 13 -> cmd_area width 11 (margin 1 each side)
        // -> cmd_input_area x=3, width=7 -> prompt "❯ " width 2 -> max_cmd_len = 5
        view.init("abcdefghij".to_string());

        // At end: window scrolls to show tail with room for cursor at rightmost input cell
        let (row, cursor) = draw_try(&mut view, 13, 6);
        assert!(row.contains("❯ ghij"));
        assert_eq!(cursor.x, 3 + 2 + 4);
        assert_eq!(cursor.y, 1);

        // Moving to start scrolls viewport back to beginning
        view.cursor_pos = 0;
        let (row, cursor) = draw_try(&mut view, 13, 6);
        assert!(row.contains("❯ abcde"));
        assert_eq!(cursor.x, 3 + 2);

        // Moving right within visible window moves cursor without scrolling
        view.cursor_pos = 3;
        let (row, cursor) = draw_try(&mut view, 13, 6);
        assert!(row.contains("❯ abcde"));
        assert_eq!(cursor.x, 3 + 2 + 3);

        // Deleting from the end pulls the viewport back rather than showing a blank input
        view.cursor_pos = 10;
        draw_try(&mut view, 13, 6);
        view.command.truncate(6); // "abcdef"
        view.cursor_pos = 6;
        let (row, cursor) = draw_try(&mut view, 13, 6);
        assert!(row.contains("❯ cdef"));
        assert_eq!(cursor.x, 3 + 2 + 4);

        // Zero available width must not panic
        assert_eq!(view.visible_command(0), ("", 0));
    }

    #[test]
    fn draw_positions_cursor_with_wide_characters() {
        let mut view = TryView::new(Value::test_nothing(), ExploreConfig::default());
        // Total width 13 -> cmd_input_area x=3, width=7, prompt width=2, max_cmd_len=5
        view.init("你好世界".to_string());

        // At end (char 4, width 8 >= 5): scrolls to "世界" (width 4), cursor at offset 4
        assert_eq!(view.visible_command(5), ("世界", 4));
        let (_, cursor) = draw_try(&mut view, 13, 6);
        assert_eq!(cursor.x, 3 + 2 + 4);

        // Moving to char 1 scrolls left just enough so char 1 ('好') is at offset 0
        view.cursor_pos = 1;
        assert_eq!(view.visible_command(5), ("好世", 0));
        let (_, cursor) = draw_try(&mut view, 13, 6);
        assert_eq!(cursor.x, 3 + 2);

        // Moving to start then right by 1 keeps start visible and places cursor after '你' (width 2)
        view.cursor_pos = 0;
        assert_eq!(view.visible_command(5), ("你好", 0));
        view.cursor_pos = 1;
        assert_eq!(view.visible_command(5), ("你好", 2));
        let (_, cursor) = draw_try(&mut view, 13, 6);
        assert_eq!(cursor.x, 3 + 2 + 2);

        // Stepping onto a wide char that needs 2 cells at the right edge scrolls it into view
        view.cursor_pos = 2;
        assert_eq!(view.visible_command(5), ("好世", 2));
        let (_, cursor) = draw_try(&mut view, 13, 6);
        assert_eq!(cursor.x, 3 + 2 + 2);

        view.init("abcd界xyz".to_string());
        view.cursor_pos = 4;
        assert_eq!(view.visible_command(5), ("bcd界", 3));
        let (_, cursor) = draw_try(&mut view, 13, 6);
        assert_eq!(cursor.x, 3 + 2 + 3);

        // Emoji ZWJ sequences count by drawn width rather than per-codepoint sum
        view.init("x 👨\u{200d}👩\u{200d}👧 abcdef".to_string());
        assert_eq!(
            view.visible_command(12),
            ("x 👨\u{200d}👩\u{200d}👧 abcdef", 11)
        );
    }

    #[test]
    fn expand_key_in_table_mode_propagates_command() {
        let mut h = TryHarness::with_input(
            Value::test_list(vec![
                Value::test_record(record! {
                    "a" => Value::test_string("long cell value to expand"),
                    "b" => Value::test_int(2),
                }),
                Value::test_record(record! {
                    "a" => Value::test_string("second"),
                    "b" => Value::test_int(4),
                }),
            ]),
            ExploreConfig {
                try_reactive: true,
                ..Default::default()
            },
        );

        // In command mode, pressing 'e' edits the command text rather than triggering expand.
        assert!(matches!(h.press(KeyCode::Char('e')), Transition::Ok));
        assert_eq!(h.view.command, "e");
        h.press(KeyCode::Backspace);

        // Reactive evaluation populates the results table.
        h.type_str("[$in.0]");
        assert!(h.view.table.is_some());

        // Focus results table and trigger expand in view mode (whole filtered table).
        assert!(matches!(h.press(KeyCode::Down), Transition::Ok));
        assert!(h.view.view_mode);
        assert!(matches!(
            h.press(KeyCode::Char('e')),
            Transition::Cmd(cmd) if cmd == "expand"
        ));
        assert_eq!(
            h.view.exit(),
            Some(Value::test_list(vec![Value::test_record(record! {
                "a" => Value::test_string("long cell value to expand"),
                "b" => Value::test_int(2),
            })]))
        );

        // Enter cell selection (cursor mode) and trigger expand on the selected cell.
        assert!(matches!(h.press(KeyCode::Enter), Transition::Ok));
        assert!(matches!(
            h.press(KeyCode::Char('e')),
            Transition::Cmd(cmd) if cmd == "expand"
        ));
        assert_eq!(
            h.view.exit(),
            Some(Value::test_string("long cell value to expand"))
        );

        // Move to the next column and verify expand targets that cell too.
        assert!(matches!(h.press(KeyCode::Right), Transition::Ok));
        assert!(matches!(
            h.press(KeyCode::Char('e')),
            Transition::Cmd(cmd) if cmd == "expand"
        ));
        assert_eq!(h.view.exit(), Some(Value::test_int(2)));

        // Command text, cursor, and table focus remain intact.
        assert_eq!(h.view.command, "[$in.0]");
        assert_eq!(h.view.cursor_pos, 7);
        assert!(h.view.view_mode);
    }

    #[test]
    fn emacs_keybindings() {
        // Reactive Emacs mode: cursor motion does not eval; mutating Ctrl+k/Ctrl+u do, no-ops don't.
        let mut h = TryHarness::new(ExploreConfig {
            try_reactive: true,
            ..Default::default()
        });
        h.view.init("héllo 界".to_string());

        h.press_with(KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert_eq!(h.view.cursor_pos, 6);
        assert!(h.info.report.is_none());

        h.press_with(KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert_eq!(h.view.command, "héllo ");
        assert!(h.info.report.is_some());

        h.info.report = None;
        h.press_with(KeyCode::Char('k'), KeyModifiers::CONTROL);
        assert!(h.info.report.is_none());

        h.press_with(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert!(h.view.command.is_empty());
        assert_eq!(h.view.cursor_pos, 0);
        assert!(h.info.report.is_some());

        h.info.report = None;
        h.press_with(KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert!(h.info.report.is_none());

        // Non-reactive Emacs mode: Ctrl+j submits like Enter.
        let mut h = TryHarness::new(ExploreConfig::default());
        h.view.init("$in".to_string());
        assert!(matches!(
            h.press_with(KeyCode::Char('j'), KeyModifiers::CONTROL),
            Transition::Ok
        ));
        assert!(h.info.report.is_some());
        assert!(h.view.table.is_some());
    }

    /// Vi mode: Emacs chords neither edit/submit nor insert literal characters.
    #[rstest]
    #[case::ctrl_a('a')]
    #[case::ctrl_e('e')]
    #[case::ctrl_b('b')]
    #[case::ctrl_f('f')]
    #[case::ctrl_u('u')]
    #[case::ctrl_k('k')]
    #[case::ctrl_j('j')]
    fn vi_mode_ignores_emacs_chords(#[case] c: char) {
        let mut h = TryHarness::new(ExploreConfig::default());
        h.set_edit_mode(EditBindings::Vi);
        h.view.init("héllo 界".to_string());
        h.press(KeyCode::Left);
        assert!(matches!(
            h.press_with(KeyCode::Char(c), KeyModifiers::CONTROL),
            Transition::Ok
        ));
        assert_eq!(h.view.command, "héllo 界");
        assert_eq!(h.view.cursor_pos, 6);
        assert!(h.info.report.is_none());
        assert!(h.view.table.is_none());
    }
}
