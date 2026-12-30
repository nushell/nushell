use crate::{
    NuHelpCompleter,
    completion_panel::NuPanel,
    completions::{ExamplesCompleter, Late, TerminalTaken},
    menus::{MenuLine, NuMenuCompleter, SourceMode, SourcedMenu, refreshed_menu, refreshing_menu},
};
use crossterm::event::{KeyCode, KeyModifiers};
use nu_ansi_term::Style;
use nu_color_config::{color_record_to_nustyle, lookup_ansi_color_style};
use nu_protocol::{
    Config, EditBindings, EditModeName, KeyCodeSpec, KeyModifier, MenuInputMode, MenuLayout,
    MenuOutputMode, ParsedKeybinding, ParsedMenu, Record, ShellError, Span, Type,
    VALID_KEYBINDING_MODES, Value, default_menus,
    engine::{Closure, EngineState, Stack},
    extract_value,
};
use reedline::{
    ColumnarMenu, DescriptionMenu, DescriptionMode, DescriptionPosition, Direction, EditCommand,
    EditCommandDiscriminants, FindStop, Granularity, IdeMenu, InputMode, Keybindings, ListMenu,
    Menu, MenuBuilder, MotionTarget, OutputMode, PanelMenu, PromptEditMode,
    PromptEditModeDiscriminants, PromptHelixMode, PromptViMode, Reedline, ReedlineEvent,
    ReedlineEventDiscriminants, ReedlineMenu, TextObject, TextObjectBracket, TextObjectQuote,
    TextObjectScope, TextObjectType, TraversalDirection, WordEdge, WordKind,
    default_emacs_keybindings, default_vi_insert_keybindings, default_vi_normal_keybindings,
    default_vi_visual_keybindings,
};
use reedline::{
    default_helix_insert_keybindings, default_helix_normal_keybindings,
    default_helix_select_keybindings,
};
use std::{str::FromStr, sync::Arc};

// Adds all menus from `$env.config.menus` (defaults live on `Config::default()`).
pub(crate) fn add_menus(
    mut line_editor: Reedline,
    engine_state_ref: Arc<EngineState>,
    stack: &Stack,
    config: Arc<Config>,
    terminal_taken: &TerminalTaken,
) -> Result<Reedline, ShellError> {
    line_editor = line_editor.clear_menus();

    // What a binding cannot be read as is reported where bindings are made.
    let events: Vec<ReedlineEvent> = config
        .keybindings
        .iter()
        .filter_map(|keybinding| parse_event(&keybinding.event, &config).ok()?)
        .collect();
    for menu in &config.menus {
        line_editor = add_menu(
            line_editor,
            menu,
            engine_state_ref.clone(),
            stack,
            config.clone(),
            terminal_taken,
        )?;
        let name = menu.name.to_expanded_string("", &config);
        if events.iter().any(|event| opens_refreshed(event, &name)) {
            let twin = ParsedMenu {
                name: Value::string(refreshing_menu(&name), menu.name.span()),
                ..menu.clone()
            };
            line_editor = add_menu(
                line_editor,
                &twin,
                engine_state_ref.clone(),
                stack,
                config.clone(),
                terminal_taken,
            )?;
        }
    }

    Ok(line_editor)
}

/// Whether `event` opens the twin of `menu`, as one that says `refresh: true` does.
fn opens_refreshed(event: &ReedlineEvent, menu: &str) -> bool {
    match event {
        ReedlineEvent::Menu(name) => refreshed_menu(name) == Some(menu),
        ReedlineEvent::UntilFound(events) | ReedlineEvent::Multiple(events) => {
            events.iter().any(|event| opens_refreshed(event, menu))
        }
        _ => false,
    }
}

/// Menu with no `source`, as the default `completion_menu` and `ide_completion_menu` are.
///
/// It closes once a typed space, `;` or `|` ends the word it was opened for, see
/// [`COMPLETION_WORD_CHARS`]. Left open, it moves on to the next argument, and Enter accepts its
/// first suggestion instead of running the line: `git merge f<Tab>`, then typing `eature-one `
/// and Enter, would give `git merge feature-one feature-two`.
fn engine_menu<M: MenuBuilder + 'static>(menu: M, engine_state: &Arc<EngineState>) -> ReedlineMenu {
    let menu = SourcedMenu::abandoning(menu.with_word_chars(COMPLETION_WORD_CHARS));
    with_completer(menu.refreshing_twin(engine_state), engine_state)
}

/// `menu` over what answers one of its name, however it is laid out: the examples for the
/// [`EXAMPLES_MENU`], and the line editor's own completer for another.
fn with_completer(menu: impl Menu + 'static, engine_state: &Arc<EngineState>) -> ReedlineMenu {
    let examples = lists_examples(menu.name());
    let menu = Box::new(menu);
    match examples {
        true => ReedlineMenu::WithCompleter {
            menu,
            completer: Box::new(ExamplesCompleter::new(Arc::clone(engine_state))),
        },
        false => ReedlineMenu::EngineCompleter(menu),
    }
}

/// The menu that lists the examples of the command at the cursor.
const EXAMPLES_MENU: &str = "examples_menu";

/// Whether the menu `name` is the [`EXAMPLES_MENU`] or its refreshing twin.
fn lists_examples(name: &str) -> bool {
    refreshed_menu(name).unwrap_or(name) == EXAMPLES_MENU
}

/// Whether `menu` is shown as a [`PanelMenu`]: a completion menu or its refreshing twin that is
/// laid out as it is by default or as a list. Another layout is one that was asked for.
fn is_panel(menu: &ParsedMenu, config: &Config) -> Result<bool, ShellError> {
    let name = menu.name.to_expanded_string("", config);
    let name = refreshed_menu(&name).unwrap_or(&name);
    if menu.source.is_some()
        || !matches!(
            name,
            "completion_menu" | "ide_completion_menu" | EXAMPLES_MENU
        )
    {
        return Ok(false);
    }
    let stock = |stock: &ParsedMenu| {
        stock.name.as_str().is_ok_and(|of| of == name) && stock.r#type == menu.r#type
    };
    Ok(menu.layout(config)? == MenuLayout::List || default_menus().iter().any(stock))
}

/// True when a completion menu of `config` resolves to [`PanelMenu`] (so dimmed `blocked_by`
/// suggestions can be displayed without being selectable).
pub(crate) fn uses_completion_panel(config: &Config) -> bool {
    config
        .menus
        .iter()
        .any(|menu| is_panel(menu, config).unwrap_or(false))
}

fn add_menu(
    line_editor: Reedline,
    menu: &ParsedMenu,
    engine_state: Arc<EngineState>,
    stack: &Stack,
    config: Arc<Config>,
    terminal_taken: &TerminalTaken,
) -> Result<Reedline, ShellError> {
    if is_panel(menu, &config)? {
        return add_panel_menu(line_editor, menu, engine_state, stack, &config);
    }
    // `nu-protocol` reads the layout, and checks it when the list is assigned.
    match menu.layout(&config)? {
        MenuLayout::Columnar => add_columnar_menu(
            line_editor,
            menu,
            engine_state,
            stack,
            &config,
            terminal_taken,
        ),
        MenuLayout::List => add_list_menu(
            line_editor,
            menu,
            engine_state,
            stack,
            config,
            terminal_taken,
        ),
        MenuLayout::Ide => add_ide_menu(
            line_editor,
            menu,
            engine_state,
            stack,
            config,
            terminal_taken,
        ),
        MenuLayout::Description => add_description_menu(
            line_editor,
            menu,
            engine_state,
            stack,
            config,
            terminal_taken,
        ),
    }
}

// Adds the completion panel to the editor engine
fn add_panel_menu(
    mut line_editor: Reedline,
    menu: &ParsedMenu,
    engine_state: Arc<EngineState>,
    stack: &Stack,
    config: &Config,
) -> Result<Reedline, ShellError> {
    let name = menu.name.to_expanded_string("", config);
    let late = Late::new(line_editor.repaint_signal());
    let delegate = NuPanel::new(Arc::clone(&engine_state), stack, menu, config, late.clone());
    let mut panel_menu = delegate
        .configure_menu(PanelMenu::default().with_name(&name))
        .with_word_chars(COMPLETION_WORD_CHARS)
        .with_delegate(Box::new(delegate));

    if let Value::Record { val, .. } = &menu.r#type
        && let Some(page_size) = val.get("page_size")
    {
        let rows = u16::try_from(page_size.as_int()?.max(1)).unwrap_or(u16::MAX);
        panel_menu = panel_menu.with_max_rows(rows);
    }

    panel_menu = set_menu_style(panel_menu, &menu.style);

    let marker = menu.marker.to_expanded_string("", config);
    panel_menu = panel_menu.with_marker(&marker);

    let input_mode = resolve_input_mode(menu, config)?;
    panel_menu = panel_menu.with_input_mode(input_mode);
    panel_menu = apply_output_mode(panel_menu, menu.output_mode(config)?);

    panel_menu = apply_preselect(panel_menu, menu.preselect()?);
    let panel_menu = SourcedMenu::abandoning(panel_menu)
        .refreshing_twin(&engine_state)
        .told_by(late);
    Ok(line_editor.with_menu(with_completer(panel_menu, &engine_state)))
}

fn get_style(record: &Record, name: &'static str, span: Span) -> Option<Style> {
    extract_value(name, record, span)
        .ok()
        .map(|text| match text {
            Value::String { val, .. } => lookup_ansi_color_style(val),
            Value::Record { .. } => color_record_to_nustyle(text),
            _ => lookup_ansi_color_style("green"),
        })
}

fn set_menu_style<M: MenuBuilder>(mut menu: M, style: &Value) -> M {
    let span = style.span();
    let Value::Record { val, .. } = &style else {
        return menu;
    };
    if let Some(style) = get_style(val, "text", span) {
        menu = menu.with_text_style(style);
    }
    if let Some(style) = get_style(val, "selected_text", span) {
        menu = menu.with_selected_text_style(style);
    }
    if let Some(style) = get_style(val, "description_text", span) {
        menu = menu.with_description_text_style(style);
    }
    if let Some(style) = get_style(val, "match_text", span) {
        menu = menu.with_match_text_style(style);
    }
    if let Some(style) = get_style(val, "selected_match_text", span) {
        menu = menu.with_selected_match_text_style(style);
    }
    menu
}

fn parse_description_position(
    value: &Value,
    config: &Config,
) -> Result<DescriptionPosition, ShellError> {
    match value
        .to_expanded_string("", config)
        .to_ascii_lowercase()
        .as_str()
    {
        "before" => Ok(DescriptionPosition::Before),
        "after" => Ok(DescriptionPosition::After),
        other => Err(ShellError::InvalidValue {
            valid: "'before' or 'after'".into(),
            actual: format!("'{other}'"),
            span: value.span(),
        }),
    }
}

/// Menu with nushell source carrying editor line.
fn menu_with_source<M: Menu + 'static>(
    menu: M,
    source: &Closure,
    span: Span,
    stack: &Stack,
    engine_state: Arc<EngineState>,
    mode: SourceMode,
    terminal_taken: &TerminalTaken,
) -> ReedlineMenu {
    let line = MenuLine::default();
    let menu = SourcedMenu::new(menu, line.clone(), mode).refreshing_twin(&engine_state);
    let completer = NuMenuCompleter::new(
        source.block_id,
        span,
        stack.captures_to_stack(source.captures.clone()),
        engine_state,
        mode,
        line,
    )
    .with_terminal_taken(terminal_taken.clone());

    ReedlineMenu::WithCompleter {
        menu: Box::new(menu),
        completer: Box::new(completer),
    }
}

/// Every ASCII punctuation character but `;` and `|`, which end an argument as
/// a space does. As a menu's word characters, they leave those two, whitespace
/// and non-ASCII characters that aren't alphanumeric (`€`, emoji, the
/// Devanagari virama) as the typed characters that end the word.
const COMPLETION_WORD_CHARS: &str = r##"!"#$%&'()*+,-./:<=>?@[\]^_`{}~"##;

/// Resolve the menu's effective reedline `InputMode` from the optional
/// `input_mode` and legacy `only_buffer_difference` fields. The result drives
/// both the reedline menu and `NuMenuCompleter`'s span math, so it must be
/// resolved exactly once, here. `nu-protocol` reads the fields, and checks them
/// when the list is assigned.
fn resolve_input_mode(menu: &ParsedMenu, config: &Config) -> Result<InputMode, ShellError> {
    Ok(match menu.input_mode(config)? {
        MenuInputMode::Diff => InputMode::Diff,
        MenuInputMode::CursorPrefix => InputMode::CursorPrefix,
        MenuInputMode::FullBuffer => InputMode::FullBuffer,
    })
}

/// Apply the optional reedline #1071 `output_mode`. Unset preserves
/// reedline's default (`suggested_span`).
fn apply_output_mode<M: MenuBuilder>(menu: M, output_mode: Option<MenuOutputMode>) -> M {
    match output_mode {
        Some(MenuOutputMode::SuggestedSpan) => menu.with_output_mode(OutputMode::SuggestedSpan),
        Some(MenuOutputMode::FullBuffer) => menu.with_output_mode(OutputMode::FullBuffer),
        Some(MenuOutputMode::ExtendToEnd) => menu.with_output_mode(OutputMode::ExtendToEnd),
        None => menu,
    }
}

/// Apply the optional `preselect`. Unset preserves reedline's default, which
/// selects the first entry as the menu opens.
fn apply_preselect<M: MenuBuilder>(menu: M, preselect: Option<bool>) -> M {
    match preselect {
        Some(preselect) => menu.with_preselect(preselect),
        None => menu,
    }
}

// Adds a columnar menu to the editor engine
pub(crate) fn add_columnar_menu(
    line_editor: Reedline,
    menu: &ParsedMenu,
    engine_state: Arc<EngineState>,
    stack: &Stack,
    config: &Config,
    terminal_taken: &TerminalTaken,
) -> Result<Reedline, ShellError> {
    let span = menu.r#type.span();
    let name = menu.name.to_expanded_string("", config);
    let mut columnar_menu = ColumnarMenu::default().with_name(&name);

    if let Value::Record { val, .. } = &menu.r#type {
        columnar_menu = match extract_value("columns", val, span) {
            Ok(columns) => {
                let columns = columns.as_int()?;
                columnar_menu.with_columns(columns as u16)
            }
            Err(_) => columnar_menu,
        };

        columnar_menu = match extract_value("col_width", val, span) {
            Ok(col_width) => {
                let col_width = col_width.as_int()?;
                columnar_menu.with_column_width(Some(col_width as usize))
            }
            Err(_) => columnar_menu.with_column_width(None),
        };

        columnar_menu = match extract_value("col_padding", val, span) {
            Ok(col_padding) => {
                let col_padding = col_padding.as_int()?;
                columnar_menu.with_column_padding(col_padding as usize)
            }
            Err(_) => columnar_menu,
        };

        columnar_menu = match extract_value("tab_traversal", val, span) {
            Ok(tab_traversal) => match tab_traversal.coerce_str()?.as_ref() {
                "vertical" => columnar_menu.with_traversal_direction(TraversalDirection::Vertical),
                "horizontal" => {
                    columnar_menu.with_traversal_direction(TraversalDirection::Horizontal)
                }
                str => {
                    return Err(ShellError::InvalidValue {
                        valid: "'horizontal' or 'vertical'".into(),
                        actual: format!("'{str}'"),
                        span: tab_traversal.span(),
                    });
                }
            },
            Err(_) => columnar_menu,
        };
    }

    columnar_menu = set_menu_style(columnar_menu, &menu.style);

    let marker = menu.marker.to_expanded_string("", config);
    columnar_menu = columnar_menu.with_marker(&marker);

    let input_mode = resolve_input_mode(menu, config)?;
    columnar_menu = columnar_menu.with_input_mode(input_mode);
    columnar_menu = apply_output_mode(columnar_menu, menu.output_mode(config)?);
    columnar_menu = apply_preselect(columnar_menu, menu.preselect()?);

    let completer = if let Some(closure) = &menu.source {
        menu_with_source(
            columnar_menu,
            closure,
            span,
            stack,
            engine_state,
            SourceMode::of(&input_mode),
            terminal_taken,
        )
    } else {
        engine_menu(columnar_menu, &engine_state)
    };

    Ok(line_editor.with_menu(completer))
}

// Adds a search menu to the line editor
pub(crate) fn add_list_menu(
    line_editor: Reedline,
    menu: &ParsedMenu,
    engine_state: Arc<EngineState>,
    stack: &Stack,
    config: Arc<Config>,
    terminal_taken: &TerminalTaken,
) -> Result<Reedline, ShellError> {
    let name = menu.name.to_expanded_string("", &config);
    let mut list_menu = ListMenu::default().with_name(&name);

    let span = menu.r#type.span();
    if let Value::Record { val, .. } = &menu.r#type {
        list_menu = match extract_value("page_size", val, span) {
            Ok(page_size) => {
                let page_size = page_size.as_int()?;
                list_menu.with_page_size(page_size as usize)
            }
            Err(_) => list_menu,
        };

        list_menu = match extract_value("description_position", val, span) {
            Ok(position) => {
                list_menu.with_description_position(parse_description_position(position, &config)?)
            }
            Err(_) => list_menu,
        };
    }

    list_menu = set_menu_style(list_menu, &menu.style);

    let marker = menu.marker.to_expanded_string("", &config);
    list_menu = list_menu.with_marker(&marker);

    let input_mode = resolve_input_mode(menu, &config)?;
    let output_mode = menu.output_mode(&config)?;
    list_menu = list_menu.with_input_mode(input_mode);
    list_menu = apply_output_mode(list_menu, output_mode);
    list_menu = apply_preselect(list_menu, menu.preselect()?);

    let completer = if let Some(closure) = &menu.source {
        let mode = SourceMode::List {
            input_mode,
            suggested_span: matches!(output_mode, None | Some(MenuOutputMode::SuggestedSpan)),
        };
        menu_with_source(
            list_menu,
            closure,
            span,
            stack,
            engine_state,
            mode,
            terminal_taken,
        )
    } else {
        ReedlineMenu::HistoryMenu(Box::new(list_menu))
    };

    Ok(line_editor.with_menu(completer))
}

// Adds an IDE menu to the line editor
pub(crate) fn add_ide_menu(
    line_editor: Reedline,
    menu: &ParsedMenu,
    engine_state: Arc<EngineState>,
    stack: &Stack,
    config: Arc<Config>,
    terminal_taken: &TerminalTaken,
) -> Result<Reedline, ShellError> {
    let span = menu.r#type.span();
    let name = menu.name.to_expanded_string("", &config);
    let mut ide_menu = IdeMenu::default().with_name(&name);

    if let Value::Record { val, .. } = &menu.r#type {
        ide_menu = match extract_value("min_completion_width", val, span) {
            Ok(min_completion_width) => {
                let min_completion_width = min_completion_width.as_int()?;
                ide_menu.with_min_completion_width(min_completion_width as u16)
            }
            Err(_) => ide_menu,
        };

        ide_menu = match extract_value("max_completion_width", val, span) {
            Ok(max_completion_width) => {
                let max_completion_width = max_completion_width.as_int()?;
                ide_menu.with_max_completion_width(max_completion_width as u16)
            }
            Err(_) => ide_menu,
        };

        ide_menu = match extract_value("max_completion_height", val, span) {
            Ok(max_completion_height) => {
                let max_completion_height = max_completion_height.as_int()?;
                ide_menu.with_max_completion_height(max_completion_height as u16)
            }
            Err(_) => ide_menu.with_max_completion_height(10u16),
        };

        ide_menu = match extract_value("padding", val, span) {
            Ok(padding) => {
                let padding = padding.as_int()?;
                ide_menu.with_padding(padding as u16)
            }
            Err(_) => ide_menu,
        };

        ide_menu = match extract_value("border", val, span) {
            Ok(border) => {
                if let Ok(border) = border.as_bool() {
                    if border {
                        ide_menu.with_default_border()
                    } else {
                        ide_menu
                    }
                } else if let Ok(border_chars) = border.as_record() {
                    let top_right = extract_value("top_right", border_chars, span)?.as_char()?;
                    let top_left = extract_value("top_left", border_chars, span)?.as_char()?;
                    let bottom_right =
                        extract_value("bottom_right", border_chars, span)?.as_char()?;
                    let bottom_left =
                        extract_value("bottom_left", border_chars, span)?.as_char()?;
                    let horizontal = extract_value("horizontal", border_chars, span)?.as_char()?;
                    let vertical = extract_value("vertical", border_chars, span)?.as_char()?;

                    ide_menu.with_border(
                        top_right,
                        top_left,
                        bottom_right,
                        bottom_left,
                        horizontal,
                        vertical,
                    )
                } else {
                    return Err(ShellError::RuntimeTypeMismatch {
                        expected: Type::custom("bool or record"),
                        actual: border.get_type(),
                        span: border.span(),
                    });
                }
            }
            Err(_) => ide_menu.with_default_border(),
        };

        ide_menu = match extract_value("cursor_offset", val, span) {
            Ok(cursor_offset) => {
                let cursor_offset = cursor_offset.as_int()?;
                ide_menu.with_cursor_offset(cursor_offset as i16)
            }
            Err(_) => ide_menu,
        };

        ide_menu = match extract_value("description_mode", val, span) {
            Ok(description_mode) => match description_mode.coerce_str()?.as_ref() {
                "left" => ide_menu.with_description_mode(DescriptionMode::Left),
                "right" => ide_menu.with_description_mode(DescriptionMode::Right),
                "prefer_right" => ide_menu.with_description_mode(DescriptionMode::PreferRight),
                str => {
                    return Err(ShellError::InvalidValue {
                        valid: "'left', 'right', or 'prefer_right'".into(),
                        actual: format!("'{str}'"),
                        span: description_mode.span(),
                    });
                }
            },
            Err(_) => ide_menu,
        };

        ide_menu = match extract_value("min_description_width", val, span) {
            Ok(min_description_width) => {
                let min_description_width = min_description_width.as_int()?;
                ide_menu.with_min_description_width(min_description_width as u16)
            }
            Err(_) => ide_menu,
        };

        ide_menu = match extract_value("max_description_width", val, span) {
            Ok(max_description_width) => {
                let max_description_width = max_description_width.as_int()?;
                ide_menu.with_max_description_width(max_description_width as u16)
            }
            Err(_) => ide_menu,
        };

        ide_menu = match extract_value("max_description_height", val, span) {
            Ok(max_description_height) => {
                let max_description_height = max_description_height.as_int()?;
                ide_menu.with_max_description_height(max_description_height as u16)
            }
            Err(_) => ide_menu,
        };

        ide_menu = match extract_value("description_offset", val, span) {
            Ok(description_padding) => {
                let description_padding = description_padding.as_int()?;
                ide_menu.with_description_offset(description_padding as u16)
            }
            Err(_) => ide_menu,
        };

        ide_menu = match extract_value("correct_cursor_pos", val, span) {
            Ok(correct_cursor_pos) => {
                let correct_cursor_pos = correct_cursor_pos.as_bool()?;
                ide_menu.with_correct_cursor_pos(correct_cursor_pos)
            }
            Err(_) => ide_menu,
        };
    }

    ide_menu = set_menu_style(ide_menu, &menu.style);

    let marker = menu.marker.to_expanded_string("", &config);
    ide_menu = ide_menu.with_marker(&marker);

    let input_mode = resolve_input_mode(menu, &config)?;
    ide_menu = ide_menu.with_input_mode(input_mode);
    ide_menu = apply_output_mode(ide_menu, menu.output_mode(&config)?);
    ide_menu = apply_preselect(ide_menu, menu.preselect()?);

    let completer = if let Some(closure) = &menu.source {
        menu_with_source(
            ide_menu,
            closure,
            span,
            stack,
            engine_state,
            SourceMode::of(&input_mode),
            terminal_taken,
        )
    } else {
        engine_menu(ide_menu, &engine_state)
    };

    Ok(line_editor.with_menu(completer))
}

// Adds a description menu to the line editor
pub(crate) fn add_description_menu(
    line_editor: Reedline,
    menu: &ParsedMenu,
    engine_state: Arc<EngineState>,
    stack: &Stack,
    config: Arc<Config>,
    terminal_taken: &TerminalTaken,
) -> Result<Reedline, ShellError> {
    let name = menu.name.to_expanded_string("", &config);
    let mut description_menu = DescriptionMenu::default().with_name(&name);

    let span = menu.r#type.span();
    if let Value::Record { val, .. } = &menu.r#type {
        description_menu = match extract_value("columns", val, span) {
            Ok(columns) => {
                let columns = columns.as_int()?;
                description_menu.with_columns(columns as u16)
            }
            Err(_) => description_menu,
        };

        description_menu = match extract_value("col_width", val, span) {
            Ok(col_width) => {
                let col_width = col_width.as_int()?;
                description_menu.with_column_width(Some(col_width as usize))
            }
            Err(_) => description_menu.with_column_width(None),
        };

        description_menu = match extract_value("col_padding", val, span) {
            Ok(col_padding) => {
                let col_padding = col_padding.as_int()?;
                description_menu.with_column_padding(col_padding as usize)
            }
            Err(_) => description_menu,
        };

        description_menu = match extract_value("selection_rows", val, span) {
            Ok(selection_rows) => {
                let selection_rows = selection_rows.as_int()?;
                description_menu.with_selection_rows(selection_rows as u16)
            }
            Err(_) => description_menu,
        };

        description_menu = match extract_value("description_rows", val, span) {
            Ok(description_rows) => {
                let description_rows = description_rows.as_int()?;
                description_menu.with_description_rows(description_rows as usize)
            }
            Err(_) => description_menu,
        };
    }

    description_menu = set_menu_style(description_menu, &menu.style);

    let marker = menu.marker.to_expanded_string("", &config);
    description_menu = description_menu.with_marker(&marker);

    let input_mode = resolve_input_mode(menu, &config)?;
    description_menu = description_menu.with_input_mode(input_mode);
    description_menu = apply_output_mode(description_menu, menu.output_mode(&config)?);
    description_menu = apply_preselect(description_menu, menu.preselect()?);

    let completer = if let Some(closure) = &menu.source {
        menu_with_source(
            description_menu,
            closure,
            span,
            stack,
            engine_state,
            SourceMode::of(&input_mode),
            terminal_taken,
        )
    } else if lists_examples(&name) {
        engine_menu(description_menu, &engine_state)
    } else {
        let menu_completer = NuHelpCompleter::new(engine_state, config);
        ReedlineMenu::WithCompleter {
            menu: Box::new(description_menu),
            completer: Box::new(menu_completer),
        }
    };

    Ok(line_editor.with_menu(completer))
}

/// The keybinding tables for one `edit_mode`, as [`create_keybindings`] builds them: one table
/// for emacs, and one per mode for vi and helix.
#[derive(Debug, Clone)]
pub enum KeybindingsMode {
    /// `edit_mode: emacs`.
    Emacs(Keybindings),
    /// `edit_mode: vi`.
    Vi {
        insert_keybindings: Keybindings,
        normal_keybindings: Keybindings,
        visual_keybindings: Keybindings,
    },
    /// `edit_mode: helix`.
    Helix {
        insert_keybindings: Keybindings,
        normal_keybindings: Keybindings,
        select_keybindings: Keybindings,
    },
}

/// The per-mode keybinding tables a parsed `$env.config.keybindings` entry can
/// target, seeded with reedline's defaults.
struct KeybindingTables {
    emacs: Keybindings,
    vi_insert: Keybindings,
    vi_normal: Keybindings,
    vi_visual: Keybindings,
    helix_insert: Keybindings,
    helix_normal: Keybindings,
    helix_select: Keybindings,
}

impl KeybindingTables {
    /// The table reedline keeps for `mode`.
    fn table_mut(&mut self, mode: EditModeName) -> &mut Keybindings {
        match mode {
            EditModeName::Emacs => &mut self.emacs,
            EditModeName::ViInsert => &mut self.vi_insert,
            EditModeName::ViNormal => &mut self.vi_normal,
            EditModeName::ViVisual => &mut self.vi_visual,
            EditModeName::HelixInsert => &mut self.helix_insert,
            EditModeName::HelixNormal => &mut self.helix_normal,
            EditModeName::HelixSelect => &mut self.helix_select,
        }
    }
}

/// The modifiers of a keybinding as crossterm's, which reedline uses.
fn crossterm_modifiers(modifiers: &[KeyModifier]) -> KeyModifiers {
    modifiers
        .iter()
        .fold(KeyModifiers::NONE, |modifiers, modifier| {
            modifiers
                | match modifier {
                    KeyModifier::Control => KeyModifiers::CONTROL,
                    KeyModifier::Shift => KeyModifiers::SHIFT,
                    KeyModifier::Alt => KeyModifiers::ALT,
                    KeyModifier::Super => KeyModifiers::SUPER,
                    KeyModifier::Hyper => KeyModifiers::HYPER,
                    KeyModifier::Meta => KeyModifiers::META,
                }
        })
}

/// The key of a keybinding as crossterm's, which reedline uses.
fn crossterm_key_code(code: KeyCodeSpec) -> KeyCode {
    match code {
        KeyCodeSpec::Backspace => KeyCode::Backspace,
        KeyCodeSpec::Enter => KeyCode::Enter,
        KeyCodeSpec::Down => KeyCode::Down,
        KeyCodeSpec::Up => KeyCode::Up,
        KeyCodeSpec::Left => KeyCode::Left,
        KeyCodeSpec::Right => KeyCode::Right,
        KeyCodeSpec::Home => KeyCode::Home,
        KeyCodeSpec::End => KeyCode::End,
        KeyCodeSpec::PageUp => KeyCode::PageUp,
        KeyCodeSpec::PageDown => KeyCode::PageDown,
        KeyCodeSpec::Tab => KeyCode::Tab,
        KeyCodeSpec::BackTab => KeyCode::BackTab,
        KeyCodeSpec::Delete => KeyCode::Delete,
        KeyCodeSpec::Insert => KeyCode::Insert,
        KeyCodeSpec::F(number) => KeyCode::F(number),
        KeyCodeSpec::Char(char) => KeyCode::Char(char),
        KeyCodeSpec::Null => KeyCode::Null,
        KeyCodeSpec::Esc => KeyCode::Esc,
    }
}

/// Writes a `$env.config.keybindings` entry into the table of each mode it names.
///
/// The key and the modes are read by `nu-protocol`, which also checks them when
/// the list is assigned. The `event` can only be read here, with reedline's types.
fn add_keybinding(
    keybinding: &ParsedKeybinding,
    config: &Config,
    tables: &mut KeybindingTables,
) -> Result<(), ShellError> {
    let modes = keybinding.modes()?;
    // An entry without a mode binds nothing, so its event is not read. Its key
    // was still checked when the list was assigned.
    if modes.is_empty() {
        return Ok(());
    }

    let modifier = crossterm_modifiers(&keybinding.modifiers()?);
    let keycode = crossterm_key_code(keybinding.key_code()?);
    let event = parse_event(&keybinding.event, config)?;

    for mode in modes {
        let table = tables.table_mut(mode);
        match &event {
            Some(event) => table.add_binding(modifier, keycode, event.clone()),
            None => {
                table.remove_binding(modifier, keycode);
            }
        }
    }

    Ok(())
}

/// Builds the keybinding tables for `config.edit_mode`: reedline's defaults for that mode, with
/// each `config.keybindings` entry added on top, or removing its key when its event is `null`.
/// These are the tables `nu`'s line editor uses, so a host that edits the command line itself can
/// honor the same keybindings.
///
/// # Errors
///
/// Returns an error when a keybinding's mode, modifier, key or event can't be read.
pub fn create_keybindings(config: &Config) -> Result<KeybindingsMode, ShellError> {
    let parsed_keybindings = &config.keybindings;

    // Reedline base maps stay library-owned; Nushell menu bindings live on
    // `config.keybindings` (including defaults from `Config::default()`).
    let mut tables = KeybindingTables {
        emacs: default_emacs_keybindings(),
        vi_insert: default_vi_insert_keybindings(),
        vi_normal: default_vi_normal_keybindings(),
        vi_visual: default_vi_visual_keybindings(),
        helix_insert: default_helix_insert_keybindings(),
        helix_normal: default_helix_normal_keybindings(),
        helix_select: default_helix_select_keybindings(),
    };

    for keybinding in parsed_keybindings {
        add_keybinding(keybinding, config, &mut tables)?
    }

    match config.edit_mode {
        EditBindings::Emacs => Ok(KeybindingsMode::Emacs(tables.emacs)),
        EditBindings::Vi => Ok(KeybindingsMode::Vi {
            insert_keybindings: tables.vi_insert,
            normal_keybindings: tables.vi_normal,
            visual_keybindings: tables.vi_visual,
        }),
        EditBindings::Helix => Ok(KeybindingsMode::Helix {
            insert_keybindings: tables.helix_insert,
            normal_keybindings: tables.helix_normal,
            select_keybindings: tables.helix_select,
        }),
    }
}

// This is displayed in `keybindings list` command
pub(crate) fn display_edit_mode(mode: PromptEditModeDiscriminants) -> Option<String> {
    match mode {
        PromptEditModeDiscriminants::Emacs => Some("emacs".into()),
        PromptEditModeDiscriminants::ViNormal => Some("vi_normal".into()),
        PromptEditModeDiscriminants::ViInsert => Some("vi_insert".into()),
        PromptEditModeDiscriminants::ViVisual => Some("vi_visual".into()),
        PromptEditModeDiscriminants::HelixNormal => Some("helix_normal".into()),
        PromptEditModeDiscriminants::HelixInsert => Some("helix_insert".into()),
        PromptEditModeDiscriminants::HelixSelect => Some("helix_select".into()),
        PromptEditModeDiscriminants::Default | PromptEditModeDiscriminants::Custom => None,
    }
}

enum EventType<'config> {
    Send(&'config Value),
    Edit(&'config Value),
    Until(&'config Value),
}

impl<'config> EventType<'config> {
    fn try_from_record(record: &'config Record, span: Span) -> Result<Self, ShellError> {
        extract_value("send", record, span)
            .map(Self::Send)
            .or_else(|_| extract_value("edit", record, span).map(Self::Edit))
            .or_else(|_| extract_value("until", record, span).map(Self::Until))
            .map_err(|_| ShellError::MissingRequiredColumn {
                column: "'send', 'edit', or 'until'",
                span,
            })
    }
}

fn parse_event(value: &Value, config: &Config) -> Result<Option<ReedlineEvent>, ShellError> {
    let span = value.span();
    match value {
        Value::Record { val: record, .. } => match EventType::try_from_record(record, span)? {
            EventType::Send(value) => event_from_record(
                value.to_expanded_string("", config).as_str(),
                record,
                config,
                span,
            )
            .map(Some),
            EventType::Edit(value) => {
                let edit = edit_from_record(
                    value.to_expanded_string("", config).as_str(),
                    record,
                    config,
                    span,
                )?;
                Ok(Some(ReedlineEvent::Edit(vec![edit])))
            }
            EventType::Until(value) => match value {
                Value::List { vals, .. } => {
                    let events = vals
                        .iter()
                        .map(|value| match parse_event(value, config) {
                            Ok(inner) => match inner {
                                None => Err(ShellError::RuntimeTypeMismatch {
                                    expected: Type::custom("record or table"),
                                    actual: value.get_type(),
                                    span: value.span(),
                                }),
                                Some(event) => Ok(event),
                            },
                            Err(e) => Err(e),
                        })
                        .collect::<Result<Vec<ReedlineEvent>, ShellError>>()?;

                    Ok(Some(ReedlineEvent::UntilFound(events)))
                }
                v => Err(ShellError::RuntimeTypeMismatch {
                    expected: Type::list(Type::Any),
                    actual: v.get_type(),
                    span: v.span(),
                }),
            },
        },
        Value::List { vals, .. } => {
            let events = vals
                .iter()
                .map(|value| match parse_event(value, config) {
                    Ok(inner) => match inner {
                        None => Err(ShellError::RuntimeTypeMismatch {
                            expected: Type::custom("record or table"),
                            actual: value.get_type(),
                            span: value.span(),
                        }),
                        Some(event) => Ok(event),
                    },
                    Err(e) => Err(e),
                })
                .collect::<Result<Vec<ReedlineEvent>, ShellError>>()?;

            Ok(Some(ReedlineEvent::Multiple(events)))
        }
        Value::Nothing { .. } => Ok(None),
        v => Err(ShellError::RuntimeTypeMismatch {
            expected: Type::custom("record, table, or nothing"),
            actual: v.get_type(),
            span: v.span(),
        }),
    }
}

fn event_from_record(
    name: &str,
    record: &Record,
    config: &Config,
    span: Span,
) -> Result<ReedlineEvent, ShellError> {
    use ReedlineEventDiscriminants as RED;
    // When updating this implementation, also update `display_reedline_event` function
    let event = match RED::from_str(name) {
        Ok(RED::None) => ReedlineEvent::None,
        Ok(RED::HistoryHintComplete) => ReedlineEvent::HistoryHintComplete,
        Ok(RED::HistoryHintWordComplete) => ReedlineEvent::HistoryHintWordComplete,
        Ok(RED::CtrlD) => ReedlineEvent::CtrlD,
        Ok(RED::CtrlC) => ReedlineEvent::CtrlC,
        Ok(RED::ClearScreen) => ReedlineEvent::ClearScreen,
        Ok(RED::ClearScrollback) => ReedlineEvent::ClearScrollback,
        Ok(RED::Enter) => ReedlineEvent::Enter,
        Ok(RED::Submit) => ReedlineEvent::Submit,
        Ok(RED::SubmitOrNewline) => ReedlineEvent::SubmitOrNewline,
        Ok(RED::Esc) => ReedlineEvent::Esc,
        Ok(RED::Repaint) => ReedlineEvent::Repaint,
        Ok(RED::PreviousHistory) => ReedlineEvent::PreviousHistory,
        Ok(RED::Up) => ReedlineEvent::Up,
        Ok(RED::Down) => ReedlineEvent::Down,
        Ok(RED::Right) => ReedlineEvent::Right,
        Ok(RED::Left) => ReedlineEvent::Left,
        Ok(RED::ToStart) => ReedlineEvent::ToStart,
        Ok(RED::ToEnd) => ReedlineEvent::ToEnd,
        Ok(RED::NextHistory) => ReedlineEvent::NextHistory,
        Ok(RED::FirstHistory) => ReedlineEvent::FirstHistory,
        Ok(RED::LeaveHistory) => ReedlineEvent::LeaveHistory,
        Ok(RED::SearchHistory) => ReedlineEvent::SearchHistory,
        Ok(RED::Menu) => {
            let menu = extract_value("name", record, span)?.to_expanded_string("", config);
            // `refresh: true` opens the menu's twin, which has completion fetch again what it
            // kept (see `add_menus`).
            let refresh = match record.get("refresh") {
                Some(refresh) => refresh.as_bool()?,
                None => false,
            };
            ReedlineEvent::Menu(if refresh {
                refreshing_menu(&menu)
            } else {
                menu
            })
        }
        Ok(RED::MenuAccept) => ReedlineEvent::MenuAccept,
        Ok(RED::MenuCancel) => ReedlineEvent::MenuCancel,
        Ok(RED::MenuNext) => ReedlineEvent::MenuNext,
        Ok(RED::MenuPrevious) => ReedlineEvent::MenuPrevious,
        Ok(RED::MenuUp) => ReedlineEvent::MenuUp,
        Ok(RED::MenuDown) => ReedlineEvent::MenuDown,
        Ok(RED::MenuLeft) => ReedlineEvent::MenuLeft,
        Ok(RED::MenuRight) => ReedlineEvent::MenuRight,
        Ok(RED::MenuPageNext) => ReedlineEvent::MenuPageNext,
        Ok(RED::MenuPagePrevious) => ReedlineEvent::MenuPagePrevious,
        Ok(RED::MenuPreviewUp) => ReedlineEvent::MenuPreviewUp,
        Ok(RED::MenuPreviewDown) => ReedlineEvent::MenuPreviewDown,
        Ok(RED::ExecuteHostCommand) => {
            let cmd = extract_value("cmd", record, span)?;
            ReedlineEvent::ExecuteHostCommand(cmd.to_expanded_string("", config))
        }
        Ok(RED::OpenEditor) => ReedlineEvent::OpenEditor,
        Ok(RED::SwitchMode) => {
            let mode = extract_value("mode", record, span)?;
            ReedlineEvent::SwitchMode(switch_mode_target(mode)?)
        }
        // Gone from reedline, lowered onto `SwitchMode` so existing configs
        // keep working. Each names a state of its own editor, so under the
        // other editor it stays inapplicable, as it always did.
        Err(_) if name.eq_ignore_ascii_case("ViChangeMode") => {
            let mode = extract_value("mode", record, span)?;
            ReedlineEvent::SwitchMode(PromptEditMode::Vi(vi_change_mode_target(mode)?))
        }
        Err(_) if name.eq_ignore_ascii_case("HelixChangeMode") => {
            let mode = extract_value("mode", record, span)?;
            ReedlineEvent::SwitchMode(PromptEditMode::Helix(helix_change_mode_target(mode)?))
        }
        // Non-sensical for user configuration:
        //
        // `ReedlineEvent::Mouse` - itself a no-op
        // `ReedlineEvent::Resize` - requires size info specifically from the ANSI resize event
        //
        // Handled above in `parse_event`:
        //
        // `ReedlineEvent::Edit`
        // `ReedlineEvent::Multiple`
        // `ReedlineEvent::UntilFound`
        Ok(RED::Mouse | RED::Resize) | Ok(RED::Edit | RED::Multiple | RED::UntilFound) | Err(_) => {
            return Err(ShellError::InvalidValue {
                valid: "a reedline event".into(),
                actual: format!("'{name}'"),
                span,
            });
        }
    };

    Ok(event)
}

/// The target of a `SwitchMode` event: the same names `mode` takes on a
/// keybinding, one editor state each.
fn switch_mode_target(mode: &Value) -> Result<PromptEditMode, ShellError> {
    use PromptEditModeDiscriminants as PEMD;
    let name = mode.as_str()?;
    let target = match PEMD::from_str(name) {
        Ok(PEMD::Emacs) => PromptEditMode::Emacs,
        Ok(PEMD::ViInsert) => PromptEditMode::Vi(PromptViMode::Insert),
        Ok(PEMD::ViNormal) => PromptEditMode::Vi(PromptViMode::Normal),
        Ok(PEMD::ViVisual) => PromptEditMode::Vi(PromptViMode::Visual),
        Ok(PEMD::HelixInsert) => PromptEditMode::Helix(PromptHelixMode::Insert),
        Ok(PEMD::HelixNormal) => PromptEditMode::Helix(PromptHelixMode::Normal),
        Ok(PEMD::HelixSelect) => PromptEditMode::Helix(PromptHelixMode::Select),
        Ok(PEMD::Default | PEMD::Custom) | Err(_) => {
            return Err(ShellError::InvalidValue {
                valid: VALID_KEYBINDING_MODES.into(),
                actual: format!("'{name}'"),
                span: mode.span(),
            });
        }
    };
    Ok(target)
}

/// `ViChangeMode mode: <string>` named the vi state without its `vi_` prefix.
fn vi_change_mode_target(mode: &Value) -> Result<PromptViMode, ShellError> {
    let name = mode.as_str()?;
    match name.to_ascii_lowercase().as_str() {
        "insert" => Ok(PromptViMode::Insert),
        "normal" => Ok(PromptViMode::Normal),
        "visual" => Ok(PromptViMode::Visual),
        _ => Err(ShellError::InvalidValue {
            valid: "'insert', 'normal', or 'visual'".into(),
            actual: format!("'{name}'"),
            span: mode.span(),
        }),
    }
}

/// `HelixChangeMode mode: <string>` named the helix state without its
/// `helix_` prefix.
fn helix_change_mode_target(mode: &Value) -> Result<PromptHelixMode, ShellError> {
    let name = mode.as_str()?;
    match name.to_ascii_lowercase().as_str() {
        "insert" => Ok(PromptHelixMode::Insert),
        "normal" => Ok(PromptHelixMode::Normal),
        "select" => Ok(PromptHelixMode::Select),
        _ => Err(ShellError::InvalidValue {
            valid: "'insert', 'normal', or 'select'".into(),
            actual: format!("'{name}'"),
            span: mode.span(),
        }),
    }
}

// This is displayed in `keybindings list` command
pub(crate) fn display_reedline_event(event: ReedlineEventDiscriminants) -> Option<&'static str> {
    use ReedlineEventDiscriminants as RED;
    Some(match event {
        RED::None => "None",
        RED::HistoryHintComplete => "HistoryHintComplete",
        RED::HistoryHintWordComplete => "HistoryHintWordComplete",
        RED::CtrlD => "CtrlD",
        RED::CtrlC => "CtrlC",
        RED::ClearScreen => "ClearScreen",
        RED::ClearScrollback => "ClearScrollback",
        RED::Enter => "Enter",
        RED::Submit => "Submit",
        RED::SubmitOrNewline => "SubmitOrNewline",
        RED::Esc => "Esc",
        RED::Edit => "event: { edit: <edit> }",
        RED::Repaint => "Repaint",
        RED::PreviousHistory => "PreviousHistory",
        RED::Up => "Up",
        RED::Down => "Down",
        RED::ToStart => "ToStart",
        RED::ToEnd => "ToEnd",
        RED::Right => "Right",
        RED::Left => "Left",
        RED::NextHistory => "NextHistory",
        RED::FirstHistory => "FirstHistory",
        RED::LeaveHistory => "LeaveHistory",
        RED::SearchHistory => "SearchHistory",
        RED::Multiple => "event: { send: list<event> }",
        RED::UntilFound => "event: { until: list<event> }",
        RED::Menu => "Menu name: <string>",
        RED::MenuAccept => "MenuAccept",
        RED::MenuCancel => "MenuCancel",
        RED::MenuNext => "MenuNext",
        RED::MenuPrevious => "MenuPrevious",
        RED::MenuUp => "MenuUp",
        RED::MenuDown => "MenuDown",
        RED::MenuLeft => "MenuLeft",
        RED::MenuRight => "MenuRight",
        RED::MenuPageNext => "MenuPageNext",
        RED::MenuPagePrevious => "MenuPagePrevious",
        RED::MenuPreviewUp => "MenuPreviewUp",
        RED::MenuPreviewDown => "MenuPreviewDown",
        RED::ExecuteHostCommand => "ExecuteHostCommand cmd: <string>",
        RED::OpenEditor => "OpenEditor",
        RED::SwitchMode => "SwitchMode mode: <string>",
        // Non-sensical for user configuration
        RED::Mouse | RED::Resize => return None,
    })
}

fn edit_from_record(
    name: &str,
    record: &Record,
    config: &Config,
    span: Span,
) -> Result<EditCommand, ShellError> {
    use EditCommandDiscriminants as ECD;
    if let Some(edit) = legacy_pair_edit(name, record, span)? {
        return Ok(edit);
    }
    // `MoveWordRightEnd` left reedline as the same move as `MoveWordRight`. It still parses, so
    // existing configs keep working.
    let name = if name.eq_ignore_ascii_case("MoveWordRightEnd") {
        "MoveWordRight"
    } else {
        name
    };
    // When updating this implementation, also update `display_edit_command` function
    let edit = match ECD::from_str(name) {
        Ok(ECD::MoveToStart) => EditCommand::MoveToStart {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveToLineStart) => EditCommand::MoveToLineStart {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveToLineNonBlankStart) => EditCommand::MoveToLineNonBlankStart {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveToEnd) => EditCommand::MoveToEnd {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveToLineEnd) => EditCommand::MoveToLineEnd {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveLineUp) => EditCommand::MoveLineUp {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveLineDown) => EditCommand::MoveLineDown {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveLeft) => EditCommand::MoveLeft {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveRight) => EditCommand::MoveRight {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveWordLeft) => EditCommand::MoveWordLeft {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveBigWordLeft) => EditCommand::MoveBigWordLeft {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveWordRight) => EditCommand::MoveWordRight {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveWordRightStart) => EditCommand::MoveWordRightStart {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveBigWordRightStart) => EditCommand::MoveBigWordRightStart {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveBigWordRightEnd) => EditCommand::MoveBigWordRightEnd {
            select: extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        },
        Ok(ECD::MoveToPosition) => {
            let value = extract_value("value", record, span)?;
            let select = extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false);

            EditCommand::MoveToPosition {
                position: value.as_int()? as usize,
                select,
            }
        }
        Ok(ECD::InsertChar) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            EditCommand::InsertChar(char)
        }
        Ok(ECD::InsertString) => {
            let value = extract_value("value", record, span)?;
            EditCommand::InsertString(value.to_expanded_string("", config))
        }
        Ok(ECD::InsertPair) => {
            let value = extract_value("open", record, span)?;
            let open = extract_char(value)?;
            let value = extract_value("close", record, span)?;
            let close = extract_char(value)?;
            EditCommand::InsertPair { open, close }
        }
        Ok(ECD::InsertNewline) => EditCommand::InsertNewline,
        Ok(ECD::InsertNewlineAbove) => EditCommand::InsertNewlineAbove,
        Ok(ECD::InsertNewlineBelow) => EditCommand::InsertNewlineBelow,
        Ok(ECD::ReplaceChar) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            EditCommand::ReplaceChar(char)
        }
        Ok(ECD::Backspace) => EditCommand::Backspace,
        Ok(ECD::BackspacePair) => {
            let value = extract_value("open", record, span)?;
            let open = extract_char(value)?;
            let value = extract_value("close", record, span)?;
            let close = extract_char(value)?;
            EditCommand::BackspacePair { open, close }
        }
        Ok(ECD::Delete) => EditCommand::Delete,
        Ok(ECD::CutCharLeft) => EditCommand::CutCharLeft,
        Ok(ECD::CutChar) => EditCommand::CutChar,
        Ok(ECD::BackspaceWord) => EditCommand::BackspaceWord,
        Ok(ECD::DeleteWord) => EditCommand::DeleteWord,
        Ok(ECD::Clear) => EditCommand::Clear,
        Ok(ECD::ClearToLineEnd) => EditCommand::ClearToLineEnd,
        Ok(ECD::Complete) => EditCommand::Complete,
        Ok(ECD::CutCurrentLine) => EditCommand::CutCurrentLine,
        Ok(ECD::CutFromStart) => EditCommand::CutFromStart,
        Ok(ECD::CutFromStartLinewise) => EditCommand::CutFromStartLinewise {
            leave_blank_line: extract_value("keep_line", record, span)
                .and_then(|value| value.as_bool())?,
        },
        Ok(ECD::CutFromLineStart) => EditCommand::CutFromLineStart,
        Ok(ECD::CutFromLineNonBlankStart) => EditCommand::CutFromLineNonBlankStart,
        Ok(ECD::CutToEnd) => EditCommand::CutToEnd,
        Ok(ECD::CutToEndLinewise) => EditCommand::CutToEndLinewise {
            leave_blank_line: extract_value("keep_line", record, span)
                .and_then(|value| value.as_bool())?,
        },
        Ok(ECD::CutToLineEnd) => EditCommand::CutToLineEnd,
        Ok(ECD::KillLine) => EditCommand::KillLine,
        Ok(ECD::CutWordLeft) => EditCommand::CutWordLeft,
        Ok(ECD::CutBigWordLeft) => EditCommand::CutBigWordLeft,
        Ok(ECD::CutWordRight) => EditCommand::CutWordRight,
        Ok(ECD::CutBigWordRight) => EditCommand::CutBigWordRight,
        Ok(ECD::CutWordRightToNext) => EditCommand::CutWordRightToNext,
        Ok(ECD::CutBigWordRightToNext) => EditCommand::CutBigWordRightToNext,
        Ok(ECD::PasteCutBufferBefore) => EditCommand::PasteCutBufferBefore,
        Ok(ECD::PasteCutBufferAfter) => EditCommand::PasteCutBufferAfter,
        Ok(ECD::UppercaseWord) => EditCommand::UppercaseWord,
        Ok(ECD::LowercaseWord) => EditCommand::LowercaseWord,
        Ok(ECD::CapitalizeChar) => EditCommand::CapitalizeChar,
        Ok(ECD::CapitalizeWord) => EditCommand::CapitalizeWord,
        Ok(ECD::SwitchcaseChar) => EditCommand::SwitchcaseChar,
        Ok(ECD::SwapWords) => EditCommand::SwapWords,
        Ok(ECD::SwapGraphemes) => EditCommand::SwapGraphemes,
        Ok(ECD::Undo) => EditCommand::Undo,
        Ok(ECD::Redo) => EditCommand::Redo,
        Ok(ECD::CutRightUntil) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            EditCommand::CutRightUntil(char)
        }
        Ok(ECD::CutRightBefore) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            EditCommand::CutRightBefore(char)
        }
        Ok(ECD::MoveRightUntil) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            let select = extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            EditCommand::MoveRightUntil { c: char, select }
        }
        Ok(ECD::MoveRightBefore) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            let select = extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            EditCommand::MoveRightBefore { c: char, select }
        }
        Ok(ECD::CutLeftUntil) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            EditCommand::CutLeftUntil(char)
        }
        Ok(ECD::CutLeftBefore) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            EditCommand::CutLeftBefore(char)
        }
        Ok(ECD::MoveLeftUntil) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            let select = extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            EditCommand::MoveLeftUntil { c: char, select }
        }
        Ok(ECD::MoveLeftBefore) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            let select = extract_value("select", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            EditCommand::MoveLeftBefore { c: char, select }
        }
        Ok(ECD::SelectAll) => EditCommand::SelectAll,
        Ok(ECD::SelectLine) => EditCommand::SelectLine,
        Ok(ECD::EraseSelection) => EditCommand::EraseSelection,
        Ok(ECD::CutSelection) => EditCommand::CutSelection {
            granularity: parse_granularity(record, config, span)?,
        },
        Ok(ECD::CopySelection) => EditCommand::CopySelection,
        Ok(ECD::LowercaseSelection) => EditCommand::LowercaseSelection,
        Ok(ECD::UppercaseSelection) => EditCommand::UppercaseSelection,
        Ok(ECD::SwitchcaseSelection) => EditCommand::SwitchcaseSelection,
        Ok(ECD::Paste) => EditCommand::Paste,
        Ok(ECD::CopyFromStart) => EditCommand::CopyFromStart,
        Ok(ECD::CopyFromStartLinewise) => EditCommand::CopyFromStartLinewise,
        Ok(ECD::CopyFromLineStart) => EditCommand::CopyFromLineStart,
        Ok(ECD::CopyFromLineNonBlankStart) => EditCommand::CopyFromLineNonBlankStart,
        Ok(ECD::CopyToEnd) => EditCommand::CopyToEnd,
        Ok(ECD::CopyToEndLinewise) => EditCommand::CopyToEndLinewise,
        Ok(ECD::CopyToLineEnd) => EditCommand::CopyToLineEnd,
        Ok(ECD::CopyCurrentLine) => EditCommand::CopyCurrentLine,
        Ok(ECD::CopyWordLeft) => EditCommand::CopyWordLeft,
        Ok(ECD::CopyBigWordLeft) => EditCommand::CopyBigWordLeft,
        Ok(ECD::CopyWordRight) => EditCommand::CopyWordRight,
        Ok(ECD::CopyBigWordRight) => EditCommand::CopyBigWordRight,
        Ok(ECD::CopyWordRightToNext) => EditCommand::CopyWordRightToNext,
        Ok(ECD::CopyBigWordRightToNext) => EditCommand::CopyBigWordRightToNext,
        Ok(ECD::CopyLeft) => EditCommand::CopyLeft,
        Ok(ECD::CopyRight) => EditCommand::CopyRight,
        Ok(ECD::CopyRightUntil) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            EditCommand::CopyRightUntil(char)
        }
        Ok(ECD::CopyRightBefore) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            EditCommand::CopyRightBefore(char)
        }
        Ok(ECD::CopyLeftUntil) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            EditCommand::CopyLeftUntil(char)
        }
        Ok(ECD::CopyLeftBefore) => {
            let value = extract_value("value", record, span)?;
            let char = extract_char(value)?;
            EditCommand::CopyLeftBefore(char)
        }
        Ok(ECD::SwapCursorAndAnchor) => EditCommand::SwapCursorAndAnchor,
        #[cfg(feature = "system-clipboard")]
        Ok(ECD::CutSelectionSystem) => EditCommand::CutSelectionSystem,
        #[cfg(feature = "system-clipboard")]
        Ok(ECD::CopySelectionSystem) => EditCommand::CopySelectionSystem,
        #[cfg(feature = "system-clipboard")]
        Ok(ECD::PasteSystem) => EditCommand::PasteSystem,
        Ok(ECD::CopyTextObject) => EditCommand::CopyTextObject {
            text_object: parse_text_object(record, config, span)?,
        },
        Ok(ECD::CutTextObject) => EditCommand::CutTextObject {
            text_object: parse_text_object(record, config, span)?,
        },
        // The verb commands take a `MotionTarget` (and, for the operators, a
        // `Granularity`) parsed from the same record. See `parse_motion_target`.
        Ok(ECD::Move) => EditCommand::Move(parse_motion_target(record, config, span)?),
        Ok(ECD::Extend) => EditCommand::Extend(parse_motion_target(record, config, span)?),
        Ok(ECD::Select) => EditCommand::Select(parse_motion_target(record, config, span)?),
        Ok(ECD::Erase) => EditCommand::Erase(parse_motion_target(record, config, span)?),
        Ok(ECD::Cut) => EditCommand::Cut {
            target: parse_motion_target(record, config, span)?,
            granularity: parse_granularity(record, config, span)?,
        },
        Ok(ECD::Copy) => EditCommand::Copy {
            target: parse_motion_target(record, config, span)?,
            granularity: parse_granularity(record, config, span)?,
        },
        Ok(ECD::Change) => EditCommand::Change {
            target: parse_motion_target(record, config, span)?,
            granularity: parse_granularity(record, config, span)?,
        },
        Ok(ECD::CollapseSelection) => {
            EditCommand::CollapseSelection(parse_direction(record, config, span)?)
        }
        Ok(ECD::PasteAtSelectionEdge) => EditCommand::PasteAtSelectionEdge {
            direction: parse_direction(record, config, span)?,
            count: parse_count(record, span),
            select_pasted: extract_value("select_pasted", record, span)
                .and_then(|value| value.as_bool())
                .unwrap_or(true),
        },
        Ok(ECD::ReplaceSelection) => EditCommand::ReplaceSelection {
            count: parse_count(record, span),
        },
        Ok(ECD::SelectTextObject) => {
            EditCommand::SelectTextObject(parse_text_object(record, config, span)?)
        }
        Ok(ECD::AddTextObject) => EditCommand::AddTextObject {
            text_object: parse_pair_type("object_type", record, config, span)?,
        },
        Ok(ECD::RemoveTextObject) => EditCommand::RemoveTextObject {
            text_object: parse_pair_type("object_type", record, config, span)?,
        },
        Ok(ECD::ReplaceTextObject) => EditCommand::ReplaceTextObject {
            old: parse_pair_type("old", record, config, span)?,
            new: parse_pair_type("new", record, config, span)?,
        },
        // `EditCommand::ReplaceChars` - Internal hack not sanely implementable as a
        // standalone binding.
        // `EditCommand::Repeat` and `EditCommand::OnSystemClipboard` wrap another
        // edit command; reedline's vi and helix modes emit them for counts and
        // registers, so they are not offered as standalone bindings either.
        // `OnSystemClipboard` gets its own arm because it is feature gated.
        Ok(ECD::ReplaceChars | ECD::Repeat) | Err(_) => {
            return Err(ShellError::InvalidValue {
                valid: "a reedline EditCommand".into(),
                actual: format!("'{name}'"),
                span,
            });
        }
        #[cfg(feature = "system-clipboard")]
        Ok(ECD::OnSystemClipboard) => {
            return Err(ShellError::InvalidValue {
                valid: "a reedline EditCommand".into(),
                actual: format!("'{name}'"),
                span,
            });
        }
    };

    Ok(edit)
}

// This is displayed in `keybindings list` command
pub(crate) fn display_edit_command(edit: EditCommandDiscriminants) -> Option<&'static str> {
    use EditCommandDiscriminants as ECD;
    Some(match edit {
        ECD::MoveToStart => "MoveToStart select?: <bool>",
        ECD::MoveToLineStart => "MoveToLineStart select?: <bool>",
        ECD::MoveToLineNonBlankStart => "MoveToLineNonBlankStart select?: <bool>",
        ECD::MoveToEnd => "MoveToEnd select?: <bool>",
        ECD::MoveToLineEnd => "MoveToLineEnd select?: <bool>",
        ECD::MoveLineUp => "MoveLineUp select?: <bool>",
        ECD::MoveLineDown => "MoveLineDown select?: <bool>",
        ECD::MoveLeft => "MoveLeft select?: <bool>",
        ECD::MoveRight => "MoveRight select?: <bool>",
        ECD::MoveWordLeft => "MoveWordLeft select?: <bool>",
        ECD::MoveBigWordLeft => "MoveBigWordLeft select?: <bool>",
        ECD::MoveWordRight => "MoveWordRight select?: <bool>",
        ECD::MoveBigWordRightEnd => "MoveBigWordRightEnd select?: <bool>",
        ECD::MoveWordRightStart => "MoveWordRightStart select?: <bool>",
        ECD::MoveBigWordRightStart => "MoveBigWordRightStart select?: <bool>",
        ECD::MoveToPosition => "MoveToPosition value: <int>, select?: <bool>",
        ECD::MoveLeftUntil => "MoveLeftUntil value: <char>, select?: <bool>",
        ECD::MoveLeftBefore => "MoveLeftBefore value: <char>, select?: <bool>",
        ECD::InsertChar => "InsertChar value: <char>",
        ECD::InsertString => "InsertString value: <string>",
        ECD::InsertPair => "InsertPair open: <char>, close: <char>",
        ECD::InsertNewline => "InsertNewline",
        ECD::InsertNewlineAbove => "InsertNewlineAbove",
        ECD::InsertNewlineBelow => "InsertNewlineBelow",
        ECD::ReplaceChar => "ReplaceChar value: <char>",
        ECD::Backspace => "Backspace",
        ECD::BackspacePair => "BackspacePair open: <char>, close: <char>",
        ECD::Delete => "Delete",
        ECD::CutCharLeft => "CutCharLeft",
        ECD::CutChar => "CutChar",
        ECD::BackspaceWord => "BackspaceWord",
        ECD::DeleteWord => "DeleteWord",
        ECD::Clear => "Clear",
        ECD::ClearToLineEnd => "ClearToLineEnd",
        ECD::Complete => "Complete",
        ECD::CutCurrentLine => "CutCurrentLine",
        ECD::CutFromStart => "CutFromStart",
        ECD::CutFromStartLinewise => "CutFromStartLinewise keep_line: <bool>",
        ECD::CutFromLineStart => "CutFromLineStart",
        ECD::CutFromLineNonBlankStart => "CutFromLineNonBlankStart",
        ECD::CutToEnd => "CutToEnd",
        ECD::CutToEndLinewise => "CutToEndLinewise keep_line: <bool>",
        ECD::CutToLineEnd => "CutToLineEnd",
        ECD::KillLine => "KillLine",
        ECD::CutWordLeft => "CutWordLeft",
        ECD::CutBigWordLeft => "CutBigWordLeft",
        ECD::CutWordRight => "CutWordRight",
        ECD::CutBigWordRight => "CutBigWordRight",
        ECD::CutWordRightToNext => "CutWordRightToNext",
        ECD::CutBigWordRightToNext => "CutBigWordRightToNext",
        ECD::PasteCutBufferBefore => "PasteCutBufferBefore",
        ECD::PasteCutBufferAfter => "PasteCutBufferAfter",
        ECD::UppercaseWord => "UppercaseWord",
        ECD::LowercaseWord => "LowercaseWord",
        ECD::SwitchcaseChar => "SwitchcaseChar",
        ECD::CapitalizeChar => "CapitalizeChar",
        ECD::CapitalizeWord => "CapitalizeWord",
        ECD::SwapWords => "SwapWords",
        ECD::SwapGraphemes => "SwapGraphemes",
        ECD::Undo => "Undo",
        ECD::Redo => "Redo",
        ECD::CutRightUntil => "CutRightUntil value: <char>",
        ECD::CutRightBefore => "CutRightBefore value: <char>",
        ECD::MoveRightUntil => "MoveRightUntil value: <char>",
        ECD::MoveRightBefore => "MoveRightBefore value: <char>",
        ECD::CutLeftUntil => "CutLeftUntil value: <char>",
        ECD::CutLeftBefore => "CutLeftBefore value: <char>",
        ECD::SelectAll => "SelectAll",
        ECD::SelectLine => "SelectLine",
        ECD::EraseSelection => "EraseSelection",
        ECD::CutSelection => "CutSelection granularity?: <string>",
        ECD::CopySelection => "CopySelection",
        ECD::LowercaseSelection => "LowercaseSelection",
        ECD::UppercaseSelection => "UppercaseSelection",
        ECD::SwitchcaseSelection => "SwitchcaseSelection",
        ECD::Paste => "Paste",
        ECD::CopyFromStart => "CopyFromStart",
        ECD::CopyFromStartLinewise => "CopyFromStartLinewise",
        ECD::CopyFromLineStart => "CopyFromLineStart",
        ECD::CopyFromLineNonBlankStart => "CopyFromLineNonBlankStart",
        ECD::CopyToEnd => "CopyToEnd",
        ECD::CopyToEndLinewise => "CopyToEndLinewise",
        ECD::CopyToLineEnd => "CopyToLineEnd",
        ECD::CopyCurrentLine => "CopyCurrentLine",
        ECD::CopyWordLeft => "CopyWordLeft",
        ECD::CopyBigWordLeft => "CopyBigWordLeft",
        ECD::CopyWordRight => "CopyWordRight",
        ECD::CopyBigWordRight => "CopyBigWordRight",
        ECD::CopyWordRightToNext => "CopyWordRightToNext",
        ECD::CopyBigWordRightToNext => "CopyBigWordRightToNext",
        ECD::CopyLeft => "CopyLeft",
        ECD::CopyRight => "CopyRight",
        ECD::CopyRightUntil => "CopyRightUntil value: <char>",
        ECD::CopyRightBefore => "CopyRightBefore value: <char>",
        ECD::CopyLeftUntil => "CopyLeftUntil value: <char>",
        ECD::CopyLeftBefore => "CopyLeftBefore value: <char>",
        ECD::SwapCursorAndAnchor => "SwapCursorAndAnchor",
        #[cfg(feature = "system-clipboard")]
        ECD::CutSelectionSystem => "CutSelectionSystem",
        #[cfg(feature = "system-clipboard")]
        ECD::CopySelectionSystem => "CopySelectionSystem",
        #[cfg(feature = "system-clipboard")]
        ECD::PasteSystem => "PasteSystem",
        ECD::CutTextObject => {
            "CutTextObject scope: <string>, object_type: <string | record>, check_next?: <bool>"
        }
        ECD::CopyTextObject => {
            "CopyTextObject scope: <string>, object_type: <string | record>, check_next?: <bool>"
        }
        ECD::Move => {
            "Move motion: <string>, direction: <string>, word_kind?: <string>, edge?: <string>, char?: <char>, stop?: <string>"
        }
        ECD::Extend => {
            "Extend motion: <string>, direction: <string>, word_kind?: <string>, edge?: <string>, char?: <char>, stop?: <string>"
        }
        ECD::Select => {
            "Select motion: <string>, direction: <string>, word_kind?: <string>, edge?: <string>, char?: <char>, stop?: <string>"
        }
        ECD::Erase => {
            "Erase motion: <string>, direction: <string>, word_kind?: <string>, edge?: <string>, char?: <char>, stop?: <string>"
        }
        ECD::Cut => {
            "Cut motion: <string>, direction: <string>, word_kind?: <string>, edge?: <string>, char?: <char>, stop?: <string>, granularity?: <string>"
        }
        ECD::Copy => {
            "Copy motion: <string>, direction: <string>, word_kind?: <string>, edge?: <string>, char?: <char>, stop?: <string>, granularity?: <string>"
        }
        ECD::Change => {
            "Change motion: <string>, direction: <string>, word_kind?: <string>, edge?: <string>, char?: <char>, stop?: <string>, granularity?: <string>"
        }
        ECD::CollapseSelection => "CollapseSelection direction: <string>",
        ECD::PasteAtSelectionEdge => {
            "PasteAtSelectionEdge direction: <string>, count?: <int>, select_pasted?: <bool>"
        }
        ECD::ReplaceSelection => "ReplaceSelection count?: <int>",
        ECD::SelectTextObject => {
            "SelectTextObject scope: <string>, object_type: <string | record>, check_next?: <bool>"
        }
        ECD::AddTextObject => "AddTextObject object_type: <string | record>",
        ECD::RemoveTextObject => "RemoveTextObject object_type: <string | record>",
        ECD::ReplaceTextObject => {
            "ReplaceTextObject old: <string | record>, new: <string | record>"
        }
        ECD::ReplaceChars | ECD::Repeat => return None,
        #[cfg(feature = "system-clipboard")]
        ECD::OnSystemClipboard => return None,
    })
}

/// Reads the optional `count` of an edit command record, defaulting to one.
fn parse_count(record: &Record, span: Span) -> usize {
    extract_value("count", record, span)
        .and_then(|value| value.as_int())
        .ok()
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(1)
}

fn extract_char(value: &Value) -> Result<char, ShellError> {
    if let Ok(str) = value.as_str() {
        let mut chars = str.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => Ok(c),
            _ => Err(ShellError::InvalidValue {
                valid: "a single character".into(),
                actual: format!("'{str}'"),
                span: value.span(),
            }),
        }
    } else {
        Err(ShellError::RuntimeTypeMismatch {
            expected: Type::String,
            actual: value.get_type(),
            span: value.span(),
        })
    }
}

fn parse_text_object(
    record: &Record,
    config: &Config,
    span: Span,
) -> Result<TextObject, ShellError> {
    let scope = extract_enum_field(
        "scope",
        record,
        config,
        span,
        "'inner' or 'around'",
        |name| match name {
            "inner" => Some(TextObjectScope::Inner),
            "around" => Some(TextObjectScope::Around),
            _ => None,
        },
    )?;

    let object_type = parse_object_type("object_type", record, config, span)?;

    // With the cursor outside any match, act on the next one unless told
    // otherwise, as these commands did before reedline made it optional.
    let check_next = extract_value("check_next", record, span)
        .and_then(|value| value.as_bool())
        .unwrap_or(true);

    Ok(TextObject {
        scope,
        object_type,
        check_next,
    })
}

const OBJECT_TYPES: &str = "'word', 'bigword', 'brackets', 'quotes', 'parentheses', \
    'square_brackets', 'curly_brackets', 'angle_brackets', 'single_quotes', 'double_quotes', \
    'backticks', or a record { left: <char>, right: <char> }";

/// A text object type by name. `brackets` and `quotes` match any of their kind,
/// the others one pair.
fn object_type_by_name(name: &str) -> Option<TextObjectType> {
    use TextObjectBracket as B;
    use TextObjectQuote as Q;
    Some(match name {
        "word" => TextObjectType::Word,
        "bigword" => TextObjectType::BigWord,
        "brackets" | "bracket" => TextObjectType::Brackets(B::All),
        "quotes" | "quote" => TextObjectType::Quotes(Q::All),
        "parentheses" | "parenthesis" => TextObjectType::Brackets(B::Parenthesis),
        "square_brackets" | "square_bracket" => TextObjectType::Brackets(B::SquareBracket),
        "curly_brackets" | "curly_bracket" => TextObjectType::Brackets(B::CurlyBracket),
        "angle_brackets" | "angle_bracket" => TextObjectType::Brackets(B::AngleBracket),
        "single_quotes" | "single_quote" => TextObjectType::Quotes(Q::SingleQuote),
        "double_quotes" | "double_quote" => TextObjectType::Quotes(Q::DoubleQuote),
        "backticks" | "backtick" => TextObjectType::Quotes(Q::Tick),
        _ => return None,
    })
}

/// Read a text object type from `field`: one of the names above, or a
/// `{ left: <char>, right: <char> }` record for any other pair.
fn parse_object_type(
    field: &'static str,
    record: &Record,
    config: &Config,
    span: Span,
) -> Result<TextObjectType, ShellError> {
    let value = extract_value(field, record, span)?;
    if let Ok(pair) = value.as_record() {
        let left = extract_char(extract_value("left", pair, value.span())?)?;
        let right = extract_char(extract_value("right", pair, value.span())?)?;
        return Ok(TextObjectType::Pair { left, right });
    }
    let name = value.to_expanded_string("", config).to_ascii_lowercase();
    object_type_by_name(&name).ok_or_else(|| ShellError::InvalidValue {
        valid: OBJECT_TYPES.into(),
        actual: format!("'{name}'"),
        span: value.span(),
    })
}

/// Like [`parse_object_type`], for the commands that insert or remove the
/// pair itself and so need exactly one: not a word, nor a whole kind.
fn parse_pair_type(
    field: &'static str,
    record: &Record,
    config: &Config,
    span: Span,
) -> Result<TextObjectType, ShellError> {
    let object_type = parse_object_type(field, record, config, span)?;
    if object_type.to_chars().is_none() {
        let value = extract_value(field, record, span)?;
        return Err(ShellError::InvalidValue {
            valid: "a single pair, such as 'parentheses' or { left: <char>, right: <char> }".into(),
            actual: format!("'{}'", value.to_expanded_string("", config)),
            span: value.span(),
        });
    }
    Ok(object_type)
}

/// `CutInsidePair`, `CopyInsidePair`, `CutAroundPair` and `CopyAroundPair`
/// left reedline for the text object commands (nushell/reedline#1188). They
/// still parse, onto the text object over their `left`/`right` pair, so
/// existing configs keep working.
fn legacy_pair_edit(
    name: &str,
    record: &Record,
    span: Span,
) -> Result<Option<EditCommand>, ShellError> {
    let (cut, scope) = match name.to_ascii_lowercase().as_str() {
        "cutinsidepair" => (true, TextObjectScope::Inner),
        "copyinsidepair" => (false, TextObjectScope::Inner),
        "cutaroundpair" => (true, TextObjectScope::Around),
        "copyaroundpair" => (false, TextObjectScope::Around),
        _ => return Ok(None),
    };
    let left = extract_char(extract_value("left", record, span)?)?;
    let right = extract_char(extract_value("right", record, span)?)?;
    let text_object = TextObject {
        scope,
        object_type: TextObjectType::Pair { left, right },
        check_next: true,
    };
    Ok(Some(if cut {
        EditCommand::CutTextObject { text_object }
    } else {
        EditCommand::CopyTextObject { text_object }
    }))
}

/// Read a lowercased string field from `record` and map it to an enum value,
/// erroring with `valid` if the field is missing or unrecognized.
fn extract_enum_field<T>(
    field: &'static str,
    record: &Record,
    config: &Config,
    span: Span,
    valid: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<T, ShellError> {
    let value = extract_value(field, record, span)?;
    let name = value.to_expanded_string("", config).to_ascii_lowercase();
    parse(&name).ok_or_else(|| ShellError::InvalidValue {
        valid: valid.into(),
        actual: format!("'{name}'"),
        span: value.span(),
    })
}

fn parse_direction(record: &Record, config: &Config, span: Span) -> Result<Direction, ShellError> {
    extract_enum_field(
        "direction",
        record,
        config,
        span,
        "'forward' or 'backward'",
        |name| match name {
            "forward" => Some(Direction::Forward),
            "backward" => Some(Direction::Backward),
            _ => None,
        },
    )
}

/// Operator span granularity; an absent field falls back to
/// `Granularity::default()` (char-wise).
fn parse_granularity(
    record: &Record,
    config: &Config,
    span: Span,
) -> Result<Granularity, ShellError> {
    if !record.contains("granularity") {
        return Ok(Granularity::default());
    }
    extract_enum_field(
        "granularity",
        record,
        config,
        span,
        "'charwise' or 'linewise'",
        |name| match name {
            "charwise" => Some(Granularity::CharWise),
            "linewise" => Some(Granularity::LineWise),
            _ => None,
        },
    )
}

/// Parse a [`MotionTarget`] from the flat fields of an edit-command record.
///
/// `motion` selects the variant; the remaining fields supply its data —
/// `direction` (forward/backward), `word_kind` (small/big), `edge` (start/end),
/// `char`, and `stop` (on/before).
///
/// `MotionTarget::Offset` is intentionally not exposed; `MoveToPosition`
/// already covers absolute cursor positions.
fn parse_motion_target(
    record: &Record,
    config: &Config,
    span: Span,
) -> Result<MotionTarget, ShellError> {
    let motion_value = extract_value("motion", record, span)?;
    let motion = motion_value
        .to_expanded_string("", config)
        .to_ascii_lowercase();
    let target = match motion.as_str() {
        "grapheme" => MotionTarget::Grapheme(parse_direction(record, config, span)?),
        "word" => MotionTarget::Word {
            kind: extract_enum_field(
                "word_kind",
                record,
                config,
                span,
                "'word' or 'longword'",
                |name| match name {
                    "word" => Some(WordKind::Word),
                    "longword" => Some(WordKind::LongWord),
                    _ => None,
                },
            )?,
            edge: extract_enum_field("edge", record, config, span, "'start' or 'end'", |name| {
                match name {
                    "start" => Some(WordEdge::Start),
                    "end" => Some(WordEdge::End),
                    _ => None,
                }
            })?,
            direction: parse_direction(record, config, span)?,
        },
        "lineedge" => MotionTarget::LineEdge(parse_direction(record, config, span)?),
        "bufferedge" => MotionTarget::BufferEdge(parse_direction(record, config, span)?),
        "line" => MotionTarget::Line(parse_direction(record, config, span)?),
        "find" => {
            let ch = extract_char(extract_value("char", record, span)?)?;
            MotionTarget::Find {
                ch,
                direction: parse_direction(record, config, span)?,
                stop: extract_enum_field(
                    "stop",
                    record,
                    config,
                    span,
                    "'on' or 'before'",
                    |name| match name {
                        "on" => Some(FindStop::On),
                        "before" => Some(FindStop::Before),
                        _ => None,
                    },
                )?,
            }
        }
        other => {
            return Err(ShellError::InvalidValue {
                valid: "a motion: 'grapheme', 'word', 'lineedge', 'bufferedge', 'line', or 'find'"
                    .into(),
                actual: format!("'{other}'"),
                span: motion_value.span(),
            });
        }
    };
    Ok(target)
}

#[cfg(test)]
mod test {
    use super::*;
    use nu_protocol::record;
    use rstest::rstest;

    #[test]
    fn test_send_event() {
        let event = record! {
            "send" => Value::test_string("Enter"),
        };

        let span = Span::test_data();
        let b = EventType::try_from_record(&event, span).unwrap();
        assert!(matches!(b, EventType::Send(_)));

        let event = Value::test_record(event);
        let config = Config::default();

        let parsed_event = parse_event(&event, &config).unwrap();
        assert_eq!(parsed_event, Some(ReedlineEvent::Enter));
    }

    #[test]
    fn test_edit_event() {
        let event = record! {
            "edit" => Value::test_string("Clear"),
        };

        let span = Span::test_data();
        let b = EventType::try_from_record(&event, span).unwrap();
        assert!(matches!(b, EventType::Edit(_)));

        let event = Value::test_record(event);
        let config = Config::default();

        let parsed_event = parse_event(&event, &config).unwrap();
        assert_eq!(
            parsed_event,
            Some(ReedlineEvent::Edit(vec![EditCommand::Clear]))
        );
    }

    #[test]
    fn test_edit_move_motion() {
        let event = Value::test_record(record! {
            "edit" => Value::test_string("Move"),
            "motion" => Value::test_string("grapheme"),
            "direction" => Value::test_string("backward"),
        });
        let config = Config::default();

        let parsed_event = parse_event(&event, &config).unwrap();
        assert_eq!(
            parsed_event,
            Some(ReedlineEvent::Edit(vec![EditCommand::Move(
                MotionTarget::Grapheme(Direction::Backward)
            )]))
        );
    }

    #[test]
    fn test_edit_cut_word_linewise() {
        let event = Value::test_record(record! {
            "edit" => Value::test_string("Cut"),
            "motion" => Value::test_string("word"),
            "word_kind" => Value::test_string("longword"),
            "edge" => Value::test_string("end"),
            "direction" => Value::test_string("forward"),
            "granularity" => Value::test_string("linewise"),
        });
        let config = Config::default();

        let parsed_event = parse_event(&event, &config).unwrap();
        assert_eq!(
            parsed_event,
            Some(ReedlineEvent::Edit(vec![EditCommand::Cut {
                target: MotionTarget::Word {
                    kind: WordKind::LongWord,
                    edge: WordEdge::End,
                    direction: Direction::Forward,
                },
                granularity: Granularity::LineWise,
            }]))
        );
    }

    #[test]
    fn test_edit_find_motion() {
        let event = Value::test_record(record! {
            "edit" => Value::test_string("Erase"),
            "motion" => Value::test_string("find"),
            "char" => Value::test_string("x"),
            "direction" => Value::test_string("forward"),
            "stop" => Value::test_string("before"),
        });
        let config = Config::default();

        let parsed_event = parse_event(&event, &config).unwrap();
        assert_eq!(
            parsed_event,
            Some(ReedlineEvent::Edit(vec![EditCommand::Erase(
                MotionTarget::Find {
                    ch: 'x',
                    direction: Direction::Forward,
                    stop: FindStop::Before,
                }
            )]))
        );
    }

    // The pair commands left reedline (nushell/reedline#1188); configs that
    // still use them get the text object command that does the same.
    #[test]
    fn test_edit_legacy_pair_commands_map_to_text_objects() {
        let config = Config::default();
        let pair = |name: &str| {
            Value::test_record(record! {
                "edit" => Value::test_string(name),
                "left" => Value::test_string("("),
                "right" => Value::test_string(")"),
            })
        };
        let text_object = |scope| TextObject {
            scope,
            object_type: TextObjectType::Pair {
                left: '(',
                right: ')',
            },
            check_next: true,
        };

        assert_eq!(
            parse_event(&pair("CutInsidePair"), &config).unwrap(),
            Some(ReedlineEvent::Edit(vec![EditCommand::CutTextObject {
                text_object: text_object(TextObjectScope::Inner)
            }]))
        );
        assert_eq!(
            parse_event(&pair("copyaroundpair"), &config).unwrap(),
            Some(ReedlineEvent::Edit(vec![EditCommand::CopyTextObject {
                text_object: text_object(TextObjectScope::Around)
            }]))
        );
    }

    #[test]
    fn test_edit_text_object_brackets() {
        let event = Value::test_record(record! {
            "edit" => Value::test_string("CutTextObject"),
            "scope" => Value::test_string("inner"),
            "object_type" => Value::test_string("brackets"),
        });
        let config = Config::default();

        assert_eq!(
            parse_event(&event, &config).unwrap(),
            Some(ReedlineEvent::Edit(vec![EditCommand::CutTextObject {
                text_object: TextObject {
                    scope: TextObjectScope::Inner,
                    object_type: TextObjectType::Brackets(TextObjectBracket::All),
                    check_next: true,
                }
            }]))
        );
    }

    fn parse_edit(fields: Record) -> Result<Option<ReedlineEvent>, ShellError> {
        parse_event(&Value::test_record(fields), &Config::default())
    }

    #[test]
    fn test_edit_text_object_named_pair_and_check_next() {
        assert_eq!(
            parse_edit(record! {
                "edit" => Value::test_string("CutTextObject"),
                "scope" => Value::test_string("around"),
                "object_type" => Value::test_string("parentheses"),
                "check_next" => Value::test_bool(false),
            })
            .unwrap(),
            Some(ReedlineEvent::Edit(vec![EditCommand::CutTextObject {
                text_object: TextObject {
                    scope: TextObjectScope::Around,
                    object_type: TextObjectType::Brackets(TextObjectBracket::Parenthesis),
                    check_next: false,
                }
            }]))
        );
    }

    #[test]
    fn test_edit_text_object_custom_pair() {
        assert_eq!(
            parse_edit(record! {
                "edit" => Value::test_string("SelectTextObject"),
                "scope" => Value::test_string("inner"),
                "object_type" => Value::test_record(record! {
                    "left" => Value::test_string("|"),
                    "right" => Value::test_string("|"),
                }),
            })
            .unwrap(),
            Some(ReedlineEvent::Edit(vec![EditCommand::SelectTextObject(
                TextObject {
                    scope: TextObjectScope::Inner,
                    object_type: TextObjectType::Pair {
                        left: '|',
                        right: '|',
                    },
                    check_next: true,
                }
            )]))
        );
    }

    #[test]
    fn test_edit_add_and_replace_text_object() {
        assert_eq!(
            parse_edit(record! {
                "edit" => Value::test_string("AddTextObject"),
                "object_type" => Value::test_string("double_quotes"),
            })
            .unwrap(),
            Some(ReedlineEvent::Edit(vec![EditCommand::AddTextObject {
                text_object: TextObjectType::Quotes(TextObjectQuote::DoubleQuote),
            }]))
        );
        assert_eq!(
            parse_edit(record! {
                "edit" => Value::test_string("ReplaceTextObject"),
                "old" => Value::test_string("parentheses"),
                "new" => Value::test_string("square_brackets"),
            })
            .unwrap(),
            Some(ReedlineEvent::Edit(vec![EditCommand::ReplaceTextObject {
                old: TextObjectType::Brackets(TextObjectBracket::Parenthesis),
                new: TextObjectType::Brackets(TextObjectBracket::SquareBracket),
            }]))
        );
    }

    // The command left reedline; the name still parses, in any case, and keeps its `select`.
    #[test]
    fn test_edit_legacy_move_word_right_end_maps_to_move_word_right() {
        for name in ["MoveWordRightEnd", "movewordrightend"] {
            assert_eq!(
                parse_edit(record! {
                    "edit" => Value::test_string(name),
                    "select" => Value::test_bool(true),
                })
                .unwrap(),
                Some(ReedlineEvent::Edit(vec![EditCommand::MoveWordRight {
                    select: true
                }]))
            );
        }
    }

    // Adding or removing needs one pair to insert or delete; a whole kind
    // would silently do nothing, so it is refused at config time.
    #[test]
    fn test_edit_remove_text_object_needs_a_single_pair() {
        assert!(
            parse_edit(record! {
                "edit" => Value::test_string("RemoveTextObject"),
                "object_type" => Value::test_string("brackets"),
            })
            .is_err()
        );
    }

    fn test_menu(input_mode: Option<Value>, only_buffer_difference: Option<Value>) -> ParsedMenu {
        ParsedMenu {
            name: Value::test_string("test_menu"),
            marker: Value::test_string("| "),
            only_buffer_difference,
            input_mode,
            output_mode: None,
            preselect: None,
            style: Value::test_nothing(),
            r#type: Value::test_nothing(),
            source: None,
        }
    }

    #[test]
    fn test_resolve_input_mode() {
        let config = Config::default();

        // input_mode alone
        assert!(matches!(
            resolve_input_mode(
                &test_menu(Some(Value::test_string("full_buffer")), None),
                &config
            ),
            Ok(InputMode::FullBuffer)
        ));

        // input_mode supersedes a conflicting legacy flag
        assert!(matches!(
            resolve_input_mode(
                &test_menu(
                    Some(Value::test_string("diff")),
                    Some(Value::test_bool(false))
                ),
                &config
            ),
            Ok(InputMode::Diff)
        ));

        // legacy flag alone maps to the equivalent mode
        assert!(matches!(
            resolve_input_mode(&test_menu(None, Some(Value::test_bool(true))), &config),
            Ok(InputMode::Diff)
        ));
        assert!(matches!(
            resolve_input_mode(&test_menu(None, Some(Value::test_bool(false))), &config),
            Ok(InputMode::CursorPrefix)
        ));

        // neither field set is a config error
        assert!(matches!(
            resolve_input_mode(&test_menu(None, None), &config),
            Err(ShellError::MissingRequiredColumn { .. })
        ));
    }

    #[test]
    fn test_parse_description_position() {
        let config = Config::default();
        assert!(matches!(
            parse_description_position(&Value::test_string("after"), &config),
            Ok(DescriptionPosition::After)
        ));
        assert!(matches!(
            parse_description_position(&Value::test_string("before"), &config),
            Ok(DescriptionPosition::Before)
        ));
        assert!(parse_description_position(&Value::test_string("nope"), &config).is_err());
    }

    // Paths, flags, cell paths and closures keep the menu open; whitespace, as
    // after `git merge feature-one `, and the `;` and `|` that end an argument
    // the same way close it.
    #[test]
    fn engine_menu_closes_where_an_argument_ends() {
        let engine_state = Arc::new(EngineState::new());
        let menu = engine_menu(ColumnarMenu::default(), &engine_state);
        for c in [' ', '\t', '\n', ';', '|'] {
            assert!(menu.settings().word_ends_at(c), "{c:?} should end the word");
        }
        for c in [
            '/', '\\', '.', '-', '_', '~', '$', '"', ')', '}', 'a', '7', 'ö',
        ] {
            assert!(!menu.settings().word_ends_at(c), "{c:?} should not end it");
        }
    }

    #[test]
    fn test_send_menu() {
        let event = record! {
            "send" =>  Value::test_string("Menu"),
            "name" =>  Value::test_string("history_menu"),
        };

        let span = Span::test_data();
        let b = EventType::try_from_record(&event, span).unwrap();
        assert!(matches!(b, EventType::Send(_)));

        let event = Value::test_record(event);
        let config = Config::default();

        let parsed_event = parse_event(&event, &config).unwrap();
        assert_eq!(
            parsed_event,
            Some(ReedlineEvent::Menu("history_menu".to_string()))
        );
    }

    #[test]
    fn test_until_event() {
        let menu_event = Value::test_record(record! {
            "send" =>  Value::test_string("Menu"),
            "name" =>  Value::test_string("history_menu"),
        });
        let enter_event = Value::test_record(record! {
            "send" => Value::test_string("Enter"),
        });
        let event = record! {
            "until" => Value::list(
                vec![menu_event, enter_event],
                Span::test_data(),
            ),
        };

        let span = Span::test_data();
        let b = EventType::try_from_record(&event, span).unwrap();
        assert!(matches!(b, EventType::Until(_)));

        let event = Value::test_record(event);
        let config = Config::default();

        let parsed_event = parse_event(&event, &config).unwrap();
        assert_eq!(
            parsed_event,
            Some(ReedlineEvent::UntilFound(vec![
                ReedlineEvent::Menu("history_menu".to_string()),
                ReedlineEvent::Enter,
            ]))
        );
    }

    #[test]
    fn test_multiple_event() {
        let menu_event = Value::test_record(record! {
            "send" => Value::test_string("Menu"),
            "name" => Value::test_string("history_menu"),
        });
        let enter_event = Value::test_record(record! {
            "send" => Value::test_string("Enter"),
        });
        let event = Value::list(vec![menu_event, enter_event], Span::test_data());

        let config = Config::default();
        let parsed_event = parse_event(&event, &config).unwrap();
        assert_eq!(
            parsed_event,
            Some(ReedlineEvent::Multiple(vec![
                ReedlineEvent::Menu("history_menu".to_string()),
                ReedlineEvent::Enter,
            ]))
        );
    }

    #[test]
    fn test_error() {
        let event = record! {
            "not_exist" => Value::test_string("Enter"),
        };

        let span = Span::test_data();
        let b = EventType::try_from_record(&event, span);
        assert!(matches!(b, Err(ShellError::MissingRequiredColumn { .. })));
    }

    #[test]
    fn test_move_without_optional_select() {
        let event = record! {
            "edit" => Value::test_string("moveleft")
        };
        let event = Value::test_record(event);
        let config = Config::default();

        let parsed_event = parse_event(&event, &config).unwrap();
        assert_eq!(
            parsed_event,
            Some(ReedlineEvent::Edit(vec![EditCommand::MoveLeft {
                select: false
            }]))
        );
    }

    #[test]
    fn test_move_with_select_false() {
        let event = record! {
            "edit" => Value::test_string("moveleft"),
            "select" => Value::test_bool(false)
        };
        let event = Value::test_record(event);
        let config = Config::default();

        let parsed_event = parse_event(&event, &config).unwrap();
        assert_eq!(
            parsed_event,
            Some(ReedlineEvent::Edit(vec![EditCommand::MoveLeft {
                select: false
            }]))
        );
    }

    #[test]
    fn test_move_with_select_true() {
        let event = record! {
            "edit" => Value::test_string("moveleft"),
            "select" => Value::test_bool(true)
        };
        let event = Value::test_record(event);
        let config = Config::default();

        let parsed_event = parse_event(&event, &config).unwrap();
        assert_eq!(
            parsed_event,
            Some(ReedlineEvent::Edit(vec![EditCommand::MoveLeft {
                select: true
            }]))
        );
    }

    #[test]
    fn default_config_keybindings_apply() {
        // Nushell menu keybindings on Config::default must parse as valid reedline events.
        let config = Config::default();
        assert!(!config.keybindings.is_empty());
        assert!(!config.menus.is_empty());
        create_keybindings(&config).expect("default keybindings should apply cleanly");
    }

    /// Whichever completion menu a key opens is the panel, until its layout is one of its own.
    #[rstest]
    #[case::the_default("completion_menu", "columnar", None, true)]
    #[case::the_other_default("ide_completion_menu", "ide", None, true)]
    #[case::a_list("completion_menu", "list", None, true)]
    #[case::of_a_width("ide_completion_menu", "ide", Some("max_completion_width"), false)]
    #[case::of_columns("completion_menu", "columnar", Some("columns"), false)]
    #[case::another_menu("history_menu", "list", None, false)]
    fn a_completion_menu_is_the_panel_unless_it_is_laid_out(
        #[case] name: &str,
        #[case] layout: &str,
        #[case] set: Option<&str>,
        #[case] panel: bool,
    ) {
        let config = Config::default();
        let named = |menu: &&ParsedMenu| menu.name.as_str().is_ok_and(|of| of == name);
        let mut menu = config.menus.iter().find(named).cloned().unwrap();
        let mut of = menu.r#type.into_record().unwrap();
        of.insert("layout", Value::test_string(layout));
        if let Some(key) = set {
            of.insert(key, Value::test_int(7));
        }
        menu.r#type = Value::test_record(of);
        assert_eq!(is_panel(&menu, &config).unwrap(), panel);
    }

    /// What a menu lists is by its name, whatever its layout, in its refreshing twin as well.
    #[rstest]
    #[case::the_examples(EXAMPLES_MENU, true)]
    #[case::completions("ide_completion_menu", false)]
    fn a_menu_lists_by_its_name(#[case] name: &str, #[case] examples: bool) {
        let engine_state = Arc::new(EngineState::new());
        for name in [name.to_owned(), refreshing_menu(name)] {
            for menu in [
                engine_menu(IdeMenu::default().with_name(&name), &engine_state),
                engine_menu(ColumnarMenu::default().with_name(&name), &engine_state),
            ] {
                let own = matches!(menu, ReedlineMenu::WithCompleter { .. });
                assert_eq!(own, examples, "{name}");
            }
        }
    }

    #[test]
    fn default_config_binds_menu_keys_in_helix_mode() {
        // The Nushell menu keybindings are mode-scoped; helix missing from that
        // list left Tab and the other menu keys unbound in both helix tables.
        let config = Config {
            edit_mode: EditBindings::Helix,
            ..Default::default()
        };
        let KeybindingsMode::Helix {
            insert_keybindings,
            normal_keybindings,
            select_keybindings,
        } = create_keybindings(&config).expect("default keybindings should apply cleanly")
        else {
            panic!("`edit_mode: helix` should produce helix keybindings");
        };

        for (table, keybindings) in [
            ("insert", insert_keybindings),
            ("normal", normal_keybindings),
            ("select", select_keybindings),
        ] {
            for (name, modifier, keycode) in [
                ("completion_menu", KeyModifiers::NONE, KeyCode::Tab),
                ("completion_previous", KeyModifiers::SHIFT, KeyCode::BackTab),
                ("history_menu", KeyModifiers::CONTROL, KeyCode::Char('r')),
                ("help_menu", KeyModifiers::NONE, KeyCode::F(1)),
            ] {
                assert!(
                    keybindings.find_binding(modifier, keycode).is_some(),
                    "`{name}` should be bound in the helix {table} table"
                );
            }
        }
    }

    #[test]
    fn helix_select_keybindings_land_in_their_own_table() {
        use nu_protocol::ParsedKeybinding;

        // `mode: helix_select` targets the select table, not the normal one it
        // used to alias onto, and the select table keeps reedline's extending
        // arrow defaults underneath.
        let keybinding = ParsedKeybinding {
            name: Some(Value::test_string("select_only")),
            modifier: Value::test_string("control"),
            keycode: Value::test_string("char_t"),
            event: Value::test_record(record! {
                "send" => Value::test_string("clearscreen"),
            }),
            mode: Value::test_string("helix_select"),
        };
        let mut config = Config {
            edit_mode: EditBindings::Helix,
            ..Default::default()
        };
        config.keybindings.push(keybinding);

        let KeybindingsMode::Helix {
            normal_keybindings,
            select_keybindings,
            ..
        } = create_keybindings(&config).expect("keybindings should apply cleanly")
        else {
            panic!("`edit_mode: helix` should produce helix keybindings");
        };

        assert_eq!(
            select_keybindings.find_binding(KeyModifiers::CONTROL, KeyCode::Char('t')),
            Some(ReedlineEvent::ClearScreen),
        );
        assert_eq!(
            normal_keybindings.find_binding(KeyModifiers::CONTROL, KeyCode::Char('t')),
            None,
            "a `helix_select` binding must not leak into the normal table"
        );
        // Spot-check the reedline select default underneath: Right extends.
        assert!(
            matches!(
                select_keybindings.find_binding(KeyModifiers::NONE, KeyCode::Right),
                Some(ReedlineEvent::Edit(_))
            ),
            "the select table should keep reedline's extending arrow defaults"
        );
    }

    #[test]
    fn test_switch_mode_event() {
        let config = Config::default();
        for (name, target) in [
            ("emacs", PromptEditMode::Emacs),
            ("vi_insert", PromptEditMode::Vi(PromptViMode::Insert)),
            ("vi_normal", PromptEditMode::Vi(PromptViMode::Normal)),
            ("vi_visual", PromptEditMode::Vi(PromptViMode::Visual)),
            (
                "helix_insert",
                PromptEditMode::Helix(PromptHelixMode::Insert),
            ),
            (
                "helix_normal",
                PromptEditMode::Helix(PromptHelixMode::Normal),
            ),
            (
                "helix_select",
                PromptEditMode::Helix(PromptHelixMode::Select),
            ),
        ] {
            let event = Value::test_record(record! {
                "send" => Value::test_string("SwitchMode"),
                "mode" => Value::test_string(name),
            });
            assert_eq!(
                parse_event(&event, &config).unwrap(),
                Some(ReedlineEvent::SwitchMode(target)),
                "`mode: {name}`"
            );
        }
    }

    #[test]
    fn test_change_mode_events_lower_onto_switch_mode() {
        // The names reedline dropped still parse, and keep their own
        // vocabulary: the state without the editor prefix.
        let config = Config::default();
        for (send, mode, target) in [
            (
                "ViChangeMode",
                "normal",
                PromptEditMode::Vi(PromptViMode::Normal),
            ),
            (
                "ViChangeMode",
                "insert",
                PromptEditMode::Vi(PromptViMode::Insert),
            ),
            (
                "vichangemode",
                "visual",
                PromptEditMode::Vi(PromptViMode::Visual),
            ),
            (
                "HelixChangeMode",
                "normal",
                PromptEditMode::Helix(PromptHelixMode::Normal),
            ),
            (
                "HelixChangeMode",
                "select",
                PromptEditMode::Helix(PromptHelixMode::Select),
            ),
        ] {
            let event = Value::test_record(record! {
                "send" => Value::test_string(send),
                "mode" => Value::test_string(mode),
            });
            assert_eq!(
                parse_event(&event, &config).unwrap(),
                Some(ReedlineEvent::SwitchMode(target)),
                "`send: {send}, mode: {mode}`"
            );
        }
    }

    #[test]
    fn test_switch_mode_rejects_an_unknown_mode() {
        let config = Config::default();
        for (send, mode) in [
            ("SwitchMode", "normal"),
            ("SwitchMode", "vi_nrmal"),
            ("ViChangeMode", "select"),
            ("HelixChangeMode", "visual"),
        ] {
            let event = Value::test_record(record! {
                "send" => Value::test_string(send),
                "mode" => Value::test_string(mode),
            });
            assert!(
                matches!(
                    parse_event(&event, &config),
                    Err(ShellError::InvalidValue { .. })
                ),
                "`send: {send}, mode: {mode}` should be rejected"
            );
        }
    }

    #[test]
    fn vi_visual_keybindings_land_in_their_own_table() {
        use nu_protocol::ParsedKeybinding;

        // `mode: vi_visual` targets the visual table, which used to be the
        // normal table itself, and the visual table keeps reedline's
        // extending arrow defaults underneath.
        let keybinding = ParsedKeybinding {
            name: Some(Value::test_string("visual_only")),
            modifier: Value::test_string("control"),
            keycode: Value::test_string("char_t"),
            event: Value::test_record(record! {
                "send" => Value::test_string("clearscreen"),
            }),
            mode: Value::test_string("vi_visual"),
        };
        let mut config = Config {
            edit_mode: EditBindings::Vi,
            ..Default::default()
        };
        config.keybindings.push(keybinding);

        let KeybindingsMode::Vi {
            normal_keybindings,
            visual_keybindings,
            ..
        } = create_keybindings(&config).expect("keybindings should apply cleanly")
        else {
            panic!("`edit_mode: vi` should produce vi keybindings");
        };

        assert_eq!(
            visual_keybindings.find_binding(KeyModifiers::CONTROL, KeyCode::Char('t')),
            Some(ReedlineEvent::ClearScreen),
        );
        assert_eq!(
            normal_keybindings.find_binding(KeyModifiers::CONTROL, KeyCode::Char('t')),
            None,
            "a `vi_visual` binding must not leak into the normal table"
        );
        assert!(
            matches!(
                visual_keybindings.find_binding(KeyModifiers::NONE, KeyCode::Right),
                Some(ReedlineEvent::Edit(_))
            ),
            "the visual table should keep reedline's extending arrow defaults"
        );
    }

    /// A binding with no name, since a name plays no part in what a key does.
    fn unnamed(keycode: &str, mode: Value, event: Value) -> ParsedKeybinding {
        ParsedKeybinding {
            name: None,
            modifier: Value::test_string("none"),
            keycode: Value::test_string(keycode),
            event,
            mode,
        }
    }

    fn send(event: &str) -> Value {
        Value::test_record(record! { "send" => Value::test_string(event) })
    }

    fn config_with(edit_mode: EditBindings, keybindings: Vec<ParsedKeybinding>) -> Config {
        Config {
            edit_mode,
            keybindings,
            ..Config::default()
        }
    }

    /// `create_keybindings` built tables for another edit mode than asked for.
    fn wrong_mode(expected: &str) -> ShellError {
        ShellError::NushellFailed {
            msg: format!("`edit_mode: {expected}` should produce {expected} keybindings"),
        }
    }

    /// The emacs table `create_keybindings` builds from `keybindings`.
    fn emacs_table(keybindings: Vec<ParsedKeybinding>) -> Result<Keybindings, ShellError> {
        let config = config_with(EditBindings::Emacs, keybindings);
        match create_keybindings(&config)? {
            KeybindingsMode::Emacs(table) => Ok(table),
            _ => Err(wrong_mode("emacs")),
        }
    }

    /// The insert table `create_keybindings` builds from `keybindings` in vi mode.
    fn vi_insert_table(keybindings: Vec<ParsedKeybinding>) -> Result<Keybindings, ShellError> {
        let config = config_with(EditBindings::Vi, keybindings);
        match create_keybindings(&config)? {
            KeybindingsMode::Vi {
                insert_keybindings, ..
            } => Ok(insert_keybindings),
            _ => Err(wrong_mode("vi")),
        }
    }

    /// The entries are applied in order, so the last one on a key wins.
    #[test]
    fn the_last_entry_on_a_key_wins() -> Result<(), ShellError> {
        let emacs = Value::test_string("emacs");
        let table = emacs_table(vec![
            unnamed("f20", emacs.clone(), send("enter")),
            unnamed("f20", emacs, send("clearscreen")),
        ])?;

        assert_eq!(
            table.find_binding(KeyModifiers::NONE, KeyCode::F(20)),
            Some(ReedlineEvent::ClearScreen),
        );
        Ok(())
    }

    /// A `null` event removes whatever is on the key, including a binding that
    /// comes from reedline's own base map rather than from the list.
    #[test]
    fn a_null_event_unbinds_a_reedline_base_binding() -> Result<(), ShellError> {
        let base = default_emacs_keybindings();
        assert!(
            base.find_binding(KeyModifiers::CONTROL, KeyCode::Char('a'))
                .is_some(),
            "the test needs a base binding to remove"
        );

        let mut unbind = unnamed("char_a", Value::test_string("emacs"), Value::test_nothing());
        unbind.modifier = Value::test_string("control");
        let table = emacs_table(vec![unbind])?;

        assert_eq!(
            table.find_binding(KeyModifiers::CONTROL, KeyCode::Char('a')),
            None
        );
        Ok(())
    }

    /// Each mode of an entry is its own spot. A later entry for fewer modes
    /// wins only in those, and the earlier one keeps the rest.
    #[test]
    fn a_later_entry_for_fewer_modes_leaves_the_other_modes_alone() -> Result<(), ShellError> {
        let wide = unnamed(
            "f20",
            Value::test_list(vec![
                Value::test_string("emacs"),
                Value::test_string("vi_insert"),
            ]),
            send("enter"),
        );
        let narrow = unnamed("f20", Value::test_string("emacs"), send("clearscreen"));
        let list = vec![wide, narrow];

        assert_eq!(
            emacs_table(list.clone())?.find_binding(KeyModifiers::NONE, KeyCode::F(20)),
            Some(ReedlineEvent::ClearScreen),
        );
        assert_eq!(
            vi_insert_table(list)?.find_binding(KeyModifiers::NONE, KeyCode::F(20)),
            Some(ReedlineEvent::Enter),
        );
        Ok(())
    }

    /// The entries are applied in one pass, so one that cannot be read fails
    /// the whole list. Assigning a list with such a key is rejected before it
    /// gets here, so this is the backstop for a config that did not go through
    /// an assignment.
    #[test]
    fn an_unreadable_key_fails_the_whole_list() {
        let emacs = Value::test_string("emacs");
        let config = config_with(
            EditBindings::Emacs,
            vec![
                unnamed("f20", emacs.clone(), send("enter")),
                unnamed("not_a_key", emacs, send("enter")),
            ],
        );

        assert!(create_keybindings(&config).is_err());
    }

    /// An event needs reedline's types, so it is read here and not when the list
    /// is assigned. One that cannot be read fails the whole list, and the way out
    /// is to filter it from the list.
    #[test]
    fn an_unreadable_event_fails_the_whole_list() {
        let emacs = Value::test_string("emacs");
        let config = config_with(
            EditBindings::Emacs,
            vec![
                unnamed("f20", emacs.clone(), send("enter")),
                unnamed("f21", emacs, send("bogus")),
            ],
        );

        assert!(create_keybindings(&config).is_err());
    }

    /// A keybinding's `mode` and the `SwitchMode` event name the edit modes of
    /// reedline's `PromptEditModeDiscriminants`, and read them alike. This fails
    /// if reedline adds a mode that one of them doesn't know.
    #[test]
    fn every_edit_mode_is_read_alike_for_a_keybinding_and_for_switch_mode() {
        use strum::IntoEnumIterator;

        for mode in PromptEditModeDiscriminants::iter() {
            let shown = display_edit_mode(mode);
            for name in shown.iter().cloned().chain([format!("{mode:?}")]) {
                let for_keybinding =
                    unnamed("enter", Value::test_string(&name), Value::test_nothing()).modes();
                let for_switch_mode = switch_mode_target(&Value::test_string(&name));

                assert_eq!(
                    for_keybinding.is_ok(),
                    for_switch_mode.is_ok(),
                    "{name} is read differently"
                );
                // Only a mode with a name of its own can be bound in or switched to.
                assert_eq!(for_keybinding.is_ok(), shown.is_some(), "{name}");
            }
        }
    }
}
