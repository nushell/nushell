//! Nushell [`PanelDelegate`] for [`reedline::PanelMenu`]: list frame titles and live structured
//! previews. The group headers from `...type` spreads, right-aligned detail columns (types, custom
//! fields, subcommand aliases, and `↻`/`≈` origin marks) and dimmed rule-blocked options come
//! with the suggestions themselves, read from their [`Detail`] when they are made.

use crate::completions::{Detail, example_preview, preview};
use crate::status_line::StatusStyles;
use nu_ansi_term::{Color, Style};
use nu_color_config::{color_record_to_nustyle, lookup_ansi_color_style};
use nu_protocol::{
    Config, SuggestionKind, Value,
    engine::{EngineState, Stack},
};
use reedline::{MenuBuilder, PanelDelegate, PanelMenu, PanelPreview, Suggestion};
use std::{path::is_separator, sync::Arc};

/// Nushell [`PanelDelegate`] driving [`PanelMenu`] styling, list titles, and live previews.
pub(crate) struct NuPanel {
    engine: Option<(Arc<EngineState>, Arc<Stack>)>,
    dim: Style,
    text_style: Style,
    selected_style: Style,
    matched_style: Style,
    selected_matched_style: Style,
    numbered: bool,
}

impl NuPanel {
    pub(crate) fn new(config: &Config, dim: Style) -> Self {
        let bar = dim.foreground.unwrap_or(StatusStyles::DEFAULT_COLOR);
        let mut selected_style = Style::new().fg(Color::White).on(bar).bold();
        let configured = config.menus.iter().find(|m| {
            matches!(
                m.name.as_str(),
                Ok("completion_menu" | "ide_completion_menu")
            )
        });
        let numbered = configured
            .and_then(|m| m.r#type.as_record().ok()?.get("layout")?.as_str().ok())
            == Some("list");

        let override_style = |key: &str, fallback: Style| match configured.map(|m| &m.style) {
            Some(Value::Record { val, .. }) => val.get(key).map_or(fallback, style_of),
            _ => fallback,
        };
        selected_style = override_style("selected_text", selected_style);
        let selected_matched_style =
            override_style("selected_match_text", selected_style.underline());

        Self {
            engine: None,
            dim: override_style("description_text", dim),
            text_style: override_style("text", Style::new()),
            selected_style,
            matched_style: override_style("match_text", Style::new().underline()),
            selected_matched_style,
            numbered,
        }
    }

    #[must_use]
    pub(crate) fn with_engine(mut self, engine_state: Arc<EngineState>, stack: &Stack) -> Self {
        let stack = Arc::new(stack.clone());
        let isolated = crate::completions::completer::isolated_stack(&engine_state, stack, true);
        self.engine = Some((engine_state, isolated));
        self
    }

    pub(crate) fn default_dim(engine_state: &EngineState, stack: &Stack, config: &Config) -> Style {
        StatusStyles::text_style(engine_state, stack, config)
    }

    pub(crate) fn configure_menu(&self, menu: PanelMenu) -> PanelMenu {
        menu.with_numbers(self.numbered)
            .with_text_style(self.text_style)
            .with_selected_text_style(self.selected_style)
            .with_description_text_style(self.dim)
            .with_match_text_style(self.matched_style)
            .with_selected_match_text_style(self.selected_matched_style)
    }
}

impl PanelDelegate for NuPanel {
    fn title(&self, suggestions: &[Suggestion]) -> Option<String> {
        shared_directory(suggestions)
            .or_else(|| shared_command(suggestions))
            .or_else(|| shared_section(suggestions))
            .map(|title| title.trim_end().to_owned())
            .filter(|title| !title.is_empty())
    }

    fn preview(&mut self, suggestion: &Suggestion, cols: u16, rows: u16) -> Option<PanelPreview> {
        let (engine_state, stack) = self.engine.as_ref()?;
        let width = cols.saturating_add(4);
        let mut made = preview::preview(engine_state, stack, suggestion, width, None);
        if made.is_empty() {
            made = example_preview(engine_state, stack, suggestion, width);
        }
        if made.is_empty() {
            return None;
        }
        let footer = made.fold_label().map(str::to_owned);
        let source_lines = if made.rows.is_empty() {
            made.more
        } else {
            made.rows
        };
        let lines: Vec<String> = source_lines
            .into_iter()
            .take(usize::from(rows.max(1)))
            .collect();
        if lines.is_empty() {
            return None;
        }
        let out = PanelPreview::new(lines);
        Some(match footer {
            Some(footer) => out.with_footer(footer),
            None => out,
        })
    }
}

fn style_of(value: &Value) -> Style {
    match value {
        Value::String { val, .. } => lookup_ansi_color_style(val),
        Value::Record { .. } => color_record_to_nustyle(value),
        _ => Style::new(),
    }
}

/// Longest common prefix of `a` and `b` truncated after the last character matching `delim`.
fn common_prefix_to<'a>(a: &'a str, b: &str, delim: impl Fn(char) -> bool) -> &'a str {
    let same = a
        .char_indices()
        .zip(b.chars())
        .take_while(|((_, x), y)| x == y)
        .last()
        .map_or(0, |((at, c), _)| at + c.len_utf8());
    &a[..a[..same].rfind(delim).map_or(0, |at| at + 1)]
}

fn shared_directory(items: &[Suggestion]) -> Option<String> {
    let mut shared: Option<&str> = None;
    for item in items {
        let kind = item.data_ref::<Detail>().and_then(|d| d.kind.as_ref());
        let shown = item.display_value();
        if !matches!(kind, Some(SuggestionKind::File | SuggestionKind::Directory))
            || shown.starts_with(['\'', '"', '`'])
        {
            return None;
        }
        let cut_at = shown
            .trim_end_matches(is_separator)
            .rfind(is_separator)
            .map_or(0, |i| i + 1);
        let parent = &shown[..cut_at];
        let dir = shared.map_or(parent, |so_far| {
            common_prefix_to(so_far, parent, is_separator)
        });
        if dir.is_empty() {
            return None;
        }
        shared = Some(dir);
    }
    shared.map(str::to_owned)
}

fn shared_command(items: &[Suggestion]) -> Option<String> {
    let (mut shared, mut subcommands): (Option<&str>, usize) = (None, 0);
    for item in items {
        let kind = item.data_ref::<Detail>().and_then(|d| d.kind.as_ref());
        if !matches!(kind, Some(SuggestionKind::Command(..))) {
            return None;
        }
        let shown = item.display_value();
        let Some(last) = shown.rfind(' ') else {
            continue;
        };
        let parent = &shown[..=last];
        let cmd = shared.map_or(parent, |so_far| {
            common_prefix_to(so_far, parent, |c| c == ' ')
        });
        if cmd.is_empty() {
            return None;
        }
        shared = Some(cmd);
        subcommands += 1;
    }
    shared.filter(|_| subcommands >= 2).map(str::to_owned)
}

fn shared_section(items: &[Suggestion]) -> Option<String> {
    let mut sections = items
        .iter()
        .map(|i| i.data_ref::<Detail>().and_then(|d| d.section.as_deref()));
    let first = sections.next()??;
    sections.all(|s| s == Some(first)).then(|| first.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::completions::{Kinds, SemanticSuggestion};
    use nu_protocol::{Span as NuSpan, record};
    use reedline::{Completer, CompletionResult, Editor, Menu, MenuEvent, PanelRow, Span};

    struct StaticCompleter(Vec<Suggestion>);
    impl Completer for StaticCompleter {
        fn complete(&mut self, _line: &str, _pos: usize) -> CompletionResult {
            CompletionResult::fresh(self.0.clone())
        }
    }

    /// The suggestion the editor is given for an offer of `value` with `detail`.
    fn item_with(value: &str, detail: Detail) -> Suggestion {
        let config = Config::default();
        SemanticSuggestion {
            suggestion: Suggestion {
                value: value.into(),
                span: Span::new(0, 0),
                ..Suggestion::default()
            },
            detail,
            ..SemanticSuggestion::default()
        }
        .into_suggestion(&Kinds::new(&config), &config)
    }

    fn flag_item(value: &str, group: &str, blocked_by: Option<&str>) -> Suggestion {
        let detail = Detail {
            kind: Some(SuggestionKind::Flag),
            group_title: Some(group.into()),
            blocked_by: blocked_by.map(Into::into),
            ..Detail::default()
        };
        item_with(value, detail)
    }

    #[test]
    fn group_headers_disabled_rows_titles_and_previews() {
        let items = vec![
            flag_item("--json", "Output options", None),
            flag_item("--yaml", "Output options", Some("conflicts with --json")),
            flag_item("--verbose", "Global options", None),
        ];
        let cfg = Arc::new(Config::default());
        let panel = NuPanel::new(&cfg, Style::new());
        let mut menu = panel
            .configure_menu(PanelMenu::default())
            .with_delegate(Box::new(panel));
        let mut editor = Editor::default();
        let mut completer = StaticCompleter(items);
        menu.menu_event(MenuEvent::Activate(false));
        menu.update_values(&mut editor, &mut completer);
        assert_eq!(
            menu.rows_model(),
            vec![
                PanelRow::GroupHeader("Output options".into()),
                PanelRow::Item {
                    index: 0,
                    disabled: false
                },
                PanelRow::Item {
                    index: 1,
                    disabled: true
                },
                PanelRow::GroupHeader("Global options".into()),
                PanelRow::Item {
                    index: 2,
                    disabled: false
                },
            ]
        );
        assert!(menu.can_accept_selection());
        menu.set_selection(1);
        assert!(!menu.can_accept_selection());
        let rendered = menu.menu_string(12, false);
        assert!(rendered.contains("Output options") && rendered.contains("conflicts with --json"));

        let panel = NuPanel::new(&cfg, Style::new());
        let file_kind = |k| Detail {
            kind: Some(k),
            ..Default::default()
        };
        let files = vec![
            item_with("crates/nu-cli/src/repl.rs", file_kind(SuggestionKind::File)),
            item_with(
                "crates/nu-cli/src/menus/",
                file_kind(SuggestionKind::Directory),
            ),
        ];
        assert_eq!(panel.title(&files).as_deref(), Some("crates/nu-cli/src/"));
        let sec_detail = Detail {
            section: Some("tmux-sessions".into()),
            ..Default::default()
        };
        let sections = vec![item_with("work", sec_detail)];
        assert_eq!(panel.title(&sections).as_deref(), Some("tmux-sessions"));

        let default_ctx = nu_cmd_lang::create_default_context();
        let engine = Arc::new(nu_command::add_shell_command_context(default_ctx));
        let mut stack = Stack::new();
        let cwd = std::env::current_dir().expect("cwd");
        stack.add_env_var(
            "PWD".into(),
            Value::string(cwd.to_string_lossy(), NuSpan::unknown()),
        );
        let mut panel = NuPanel::new(&cfg, Style::new()).with_engine(engine, &stack);
        let rec =
            record! { "branch" => Value::test_string("main"), "commits" => Value::test_int(7) };
        let preview = Some(Value::test_record(rec));
        let item = item_with(
            "main",
            Detail {
                preview,
                ..Default::default()
            },
        );
        let joined = panel
            .preview(&item, 50, 10)
            .expect("preview")
            .lines
            .join("\n");
        assert!(
            joined.contains("branch") && joined.contains("main"),
            "{joined}"
        );
    }
}
