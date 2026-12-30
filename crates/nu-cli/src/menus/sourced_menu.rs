use crate::completions::Late;
use nu_protocol::engine::EngineState;
use reedline::{
    Completer, CompletionResult, Editor, InputMode, Menu, MenuEvent, MenuPlacement, MenuSettings,
    Painter, PreviewScroll, Suggestion,
};
use std::sync::Arc;

/// What a menu's name ends in when it is the twin of the menu that a binding opens with
/// `refresh: true`: see [`refreshing_menu`].
const REFRESHING: &str = " (refresh)";

/// The twin of the menu `name`, which has completion fetch again what it kept as it opens.
pub(crate) fn refreshing_menu(name: &str) -> String {
    format!("{name}{REFRESHING}")
}

/// The menu that `name` is the refreshing twin of, if it is one.
pub(crate) fn refreshed_menu(name: &str) -> Option<&str> {
    name.strip_suffix(REFRESHING)
}

/// Shared command line for menu source.
///
/// `Arc` is structural: reedline owns the menu and its completer in separate
/// boxes, so the recorded line must live in shared ownership (`Menu: Send`
/// rules out `Rc<RefCell>`). The lock never contends — reedline drives both
/// ends sequentially with `&mut` — so `parking_lot` keeps it infallible with
/// no poisoning branches.
#[derive(Clone, Default, Debug)]
pub struct MenuLine(Arc<parking_lot::Mutex<Option<String>>>);

impl MenuLine {
    /// Record current editor line.
    pub(crate) fn record(&self, line: &str) {
        *self.0.lock() = Some(line.to_owned());
    }

    /// Last recorded line.
    pub(crate) fn read(&self) -> Option<String> {
        self.0.lock().clone()
    }
}

/// How a source receives input and whether its layout is a list.
/// Reedline hands a fragment in Diff mode, so the source uses the recorded
/// line for context. Other input modes supply their own command text.
/// The wrapper and completer share this setting so they agree on the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceMode {
    Diff,
    /// List menus interpret selectors in the input they receive. Suggested
    /// spans must explicitly cover a selector to remove it on acceptance.
    List {
        input_mode: InputMode,
        suggested_span: bool,
    },
    Live,
}

impl SourceMode {
    pub(crate) fn of(mode: &InputMode) -> Self {
        match mode {
            InputMode::Diff => Self::Diff,
            _ => Self::Live,
        }
    }

    /// Whether the source uses the recorded line when it is available.
    pub(crate) fn is_diff(self) -> bool {
        matches!(
            self,
            Self::Diff
                | Self::List {
                    input_mode: InputMode::Diff,
                    ..
                }
        )
    }

    /// What the source parses, with a floored/clamped cursor.
    pub(crate) fn buffer(
        self,
        line: &MenuLine,
        handed: &str,
        pos: usize,
        replacing_start: usize,
    ) -> (String, usize) {
        let buffer = if self.is_diff() {
            line.read()
                .unwrap_or_else(|| " ".repeat(replacing_start) + handed)
        } else {
            handed.to_owned()
        };
        let cursor = buffer.floor_char_boundary(pos.min(buffer.len()));
        (buffer, cursor)
    }
}

/// What a menu has heard since it was last activated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Heard {
    /// No answer yet: the menu is neither drawn nor abandoned, whether or not it asked.
    Nothing,
    /// Answers with nothing in them.
    Empty,
    /// An answer with values. From here on an empty one means the typed text matches nothing,
    /// and the menu stays open to refill as the text changes (#19096).
    Values,
}

/// A menu's completer, noting whether it answers. Reedline asks a menu to update without saying
/// whether that had it ask, and a menu that asks for nothing holds no values either.
struct Listening<'a> {
    completer: &'a mut dyn Completer,
    answered: bool,
}

impl Completer for Listening<'_> {
    fn complete(&mut self, line: &str, pos: usize) -> CompletionResult {
        let result = self.completer.complete(line, pos);
        self.answered |= !matches!(result, CompletionResult::Pending);
        result
    }
}

/// Menu wrapper carrying the editor line to its source, and abandoning the menu when
/// the first fresh answer after activation is empty, so a cancelled picker (fzf Esc /
/// `input list` Esc) cannot leave an empty menu that relaunches on type.
pub struct SourcedMenu<M> {
    menu: M,
    line: Option<MenuLine>,
    mode: SourceMode,
    heard: Heard,
    /// The engine whose kept completions are fetched again whenever the menu opens: see
    /// [`refreshing_menu`].
    refresh: Option<Arc<EngineState>>,
    /// Says that a preview the menu went on without is made.
    late: Option<Late>,
}

impl<M> SourcedMenu<M> {
    pub fn new(menu: M, line: MenuLine, mode: SourceMode) -> Self {
        Self {
            menu,
            line: Some(line),
            mode,
            heard: Heard::Nothing,
            refresh: None,
            late: None,
        }
    }

    /// Engine-completer menus have no source line to carry, only abandon-on-empty.
    pub fn abandoning(menu: M) -> Self {
        Self {
            menu,
            line: None,
            mode: SourceMode::Live,
            heard: Heard::Nothing,
            refresh: None,
            late: None,
        }
    }

    /// Have what `engine_state`'s completion kept fetched again whenever the menu opens, if it
    /// is a [`refreshing_menu`].
    pub(crate) fn refreshing_twin(mut self, engine_state: &Arc<EngineState>) -> Self
    where
        M: Menu,
    {
        self.refresh = refreshed_menu(self.menu.name()).map(|_| Arc::clone(engine_state));
        self
    }

    /// Have the menu ask again for the preview that `late` says is made.
    pub(crate) fn told_by(mut self, late: Late) -> Self {
        self.late = Some(late);
        self
    }

    /// Whether the menu goes by the input it was given last: where the line was when it opened,
    /// or a `!3` that selects a row.
    fn needs_input(&self, editor: &Editor) -> bool
    where
        M: Menu,
    {
        let selects =
            |after: &str| after.is_empty() || after.starts_with(|c: char| c.is_ascii_digit());
        self.menu.settings().effective_input_mode() == InputMode::Diff
            || editor.get_buffer().split('!').skip(1).any(selects)
    }

    fn record(&self, editor: &Editor) {
        if let Some(line) = &self.line {
            line.record(editor.get_buffer());
        }
    }

    /// Have the menu do what it may ask `completer` for, and close it when all it has heard is
    /// empty: nothing it is still to be told more of, and no filter that has come to match nothing.
    fn listen<R>(
        &mut self,
        completer: &mut dyn Completer,
        ask: impl FnOnce(&mut M, &mut dyn Completer) -> R,
    ) -> R
    where
        M: Menu,
    {
        let mut listening = Listening {
            completer,
            answered: false,
        };
        let asked = ask(&mut self.menu, &mut listening);
        if listening.answered && self.heard != Heard::Values {
            self.heard = match self.menu.get_values() {
                [] => Heard::Empty,
                _ => Heard::Values,
            };
        }
        if self.heard == Heard::Empty
            && self.menu.is_active()
            && !self.menu.results_are_provisional()
        {
            self.menu.menu_event(MenuEvent::Deactivate);
        }
        asked
    }
}

// A method left to its default would never reach the menu inside.
#[deny(clippy::missing_trait_methods)]
impl<M: Menu> Menu for SourcedMenu<M> {
    fn settings(&self) -> &MenuSettings {
        self.menu.settings()
    }

    fn name(&self) -> &str {
        self.menu.name()
    }

    fn indicator(&self) -> &str {
        self.menu.indicator()
    }

    fn is_active(&self) -> bool {
        self.menu.is_active()
    }

    fn is_visible(&self) -> bool {
        self.heard != Heard::Nothing && self.menu.is_visible()
    }

    fn set_active(&mut self, active: bool) {
        self.menu.set_active(active);
    }

    fn clear_input(&mut self) {
        self.menu.clear_input();
    }

    fn on_activate(&mut self) {
        self.menu.on_activate();
    }

    fn on_deactivate(&mut self) {
        self.menu.on_deactivate();
    }

    fn handle_menu_event(&mut self, event: &MenuEvent) {
        self.menu.handle_menu_event(event);
    }

    fn menu_event(&mut self, event: MenuEvent) {
        if let MenuEvent::Activate(_) = event {
            self.heard = Heard::Nothing;
            if let Some(engine_state) = &self.refresh {
                crate::completions::refresh_kept(engine_state);
            }
        }
        self.menu.menu_event(event);
    }

    fn can_quick_complete(&self) -> bool {
        self.menu.can_quick_complete()
    }

    fn can_partially_complete(
        &mut self,
        values_updated: bool,
        editor: &mut Editor,
        completer: &mut dyn Completer,
    ) -> bool {
        self.record(editor);
        let spliced = self.listen(completer, |menu, completer| {
            menu.can_partially_complete(values_updated, editor, completer)
        });
        if spliced && self.mode.is_diff() && self.line.is_some() {
            // The splice ran past this wrapper, so a `Diff` source would answer
            // with pre-splice spans without a refresh (#19053); anything else
            // already saw the spliced buffer through the handed line.
            self.update_values(editor, completer);
        } else if spliced {
            self.record(editor);
        }
        spliced
    }

    fn update_values(&mut self, editor: &mut Editor, completer: &mut dyn Completer) {
        self.record(editor);
        self.listen(completer, |menu, completer| {
            menu.update_values(editor, completer)
        });
    }

    fn reset_position(&mut self) {
        self.menu.reset_position();
    }

    fn reload(&mut self, updated: bool, editor: &mut Editor, completer: &mut dyn Completer) {
        self.record(editor);
        self.listen(completer, |menu, completer| {
            menu.reload(updated, editor, completer)
        });
    }

    fn update_working_details(
        &mut self,
        editor: &mut Editor,
        completer: &mut dyn Completer,
        painter: &Painter,
    ) {
        self.record(editor);
        if let Some(late) = &self.late
            && !self.needs_input(editor)
            && late.take()
        {
            // This is how a menu is made to forget its preview.
            self.menu.clear_input();
        }
        self.listen(completer, |menu, completer| {
            menu.update_working_details(editor, completer, painter)
        });
    }

    fn replace_in_buffer(&self, editor: &mut Editor) {
        self.menu.replace_in_buffer(editor);
    }

    fn menu_required_lines(&self, terminal_columns: u16) -> u16 {
        self.menu.menu_required_lines(terminal_columns)
    }

    fn menu_string(&self, available_lines: u16, use_ansi_coloring: bool) -> String {
        self.menu.menu_string(available_lines, use_ansi_coloring)
    }

    fn min_rows(&self) -> u16 {
        self.menu.min_rows()
    }

    fn get_values(&self) -> &[Suggestion] {
        match self.heard {
            Heard::Nothing => &[],
            Heard::Empty | Heard::Values => self.menu.get_values(),
        }
    }

    fn results_are_provisional(&self) -> bool {
        self.menu.results_are_provisional()
    }

    fn is_awaiting_first_answer(&self) -> bool {
        self.heard == Heard::Nothing || self.menu.is_awaiting_first_answer()
    }

    fn set_cursor_pos(&mut self, pos: (u16, u16)) {
        self.menu.set_cursor_pos(pos);
    }

    fn placement(&self, use_ansi_coloring: bool) -> MenuPlacement {
        self.menu.placement(use_ansi_coloring)
    }

    fn selection_at(
        &self,
        column: u16,
        menu_row: u16,
        terminal_columns: u16,
        available_lines: u16,
    ) -> Option<usize> {
        self.menu
            .selection_at(column, menu_row, terminal_columns, available_lines)
    }

    fn set_selection(&mut self, index: usize) {
        self.menu.set_selection(index);
    }

    fn scroll_preview(&mut self, by: PreviewScroll) -> bool {
        self.menu.scroll_preview(by)
    }

    fn preview_at(
        &self,
        column: u16,
        menu_row: u16,
        terminal_columns: u16,
        available_lines: u16,
    ) -> bool {
        self.menu
            .preview_at(column, menu_row, terminal_columns, available_lines)
    }

    fn can_accept_selection(&self) -> bool {
        self.menu.can_accept_selection()
    }

    fn selected_description(&self) -> Option<&str> {
        self.menu.selected_description()
    }

    fn set_selection_shown(&mut self, shown: bool) {
        self.menu.set_selection_shown(shown);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reedline::{
        ColumnarMenu, DescriptionMenu, IdeMenu, ListMenu, MenuBuilder, MenuEvent, UndoBehavior,
    };
    use rstest::rstest;

    #[derive(Default)]
    struct Recorder {
        seen: Vec<(String, usize)>,
    }

    impl Completer for Recorder {
        fn complete(&mut self, line: &str, pos: usize) -> CompletionResult {
            self.seen.push((line.to_string(), pos));
            CompletionResult::fresh(vec![Suggestion {
                value: "alpha".into(),
                ..Suggestion::default()
            }])
        }
    }

    struct Empty;
    impl Completer for Empty {
        fn complete(&mut self, _line: &str, _pos: usize) -> CompletionResult {
            CompletionResult::fresh(Vec::<Suggestion>::new())
        }
    }

    /// Answers from the handed line, like a live-mode `NuMenuCompleter`.
    #[derive(Default)]
    struct PrefixSpans {
        calls: usize,
    }
    impl Completer for PrefixSpans {
        fn complete(&mut self, line: &str, _pos: usize) -> CompletionResult {
            self.calls += 1;
            let start = line.rfind(' ').map(|i| i + 1).unwrap_or(0);
            CompletionResult::fresh(vec![
                Suggestion {
                    value: "rol".into(),
                    span: reedline::Span::new(start, line.len()),
                    ..Suggestion::default()
                },
                Suggestion {
                    value: "ror".into(),
                    span: reedline::Span::new(start, line.len()),
                    ..Suggestion::default()
                },
            ])
        }
    }

    /// An IDE menu with values asks to be drawn over the lines below the cursor. Wrapped, it
    /// still does: the frame painter asks the wrapper, and would draw a block otherwise.
    #[test]
    fn the_placement_is_the_wrapped_menus() {
        let mut editor = Editor::default();
        let mut menu = SourcedMenu::abandoning(reedline::IdeMenu::default());
        menu.menu_event(MenuEvent::Activate(false));
        menu.update_values(&mut editor, &mut Recorder::default());

        assert!(matches!(
            menu.placement(true),
            MenuPlacement::Anchored { .. }
        ));
        assert_eq!(menu.placement(true), menu.menu.placement(true));
    }

    /// Reedline tells a menu with `preselect` off to draw no entry as selected until one is
    /// chosen. Lost in the wrapper, the first entry looks selected but Enter does not take it.
    #[test]
    fn the_wrapped_menu_is_told_to_hide_its_selection() {
        let mut editor = Editor::default();
        let mut menu = SourcedMenu::abandoning(reedline::IdeMenu::default());
        menu.menu_event(MenuEvent::Activate(false));
        menu.update_values(&mut editor, &mut Recorder::default());
        let selected = menu.menu_string(10, false);

        menu.set_selection_shown(false);
        assert_ne!(menu.menu_string(10, false), selected);

        menu.set_selection_shown(true);
        assert_eq!(menu.menu_string(10, false), selected);
    }

    fn active_menu() -> (Editor, SourcedMenu<ColumnarMenu>) {
        let editor = Editor::default();
        let mut menu = SourcedMenu::abandoning(ColumnarMenu::default());
        menu.menu_event(MenuEvent::Activate(false));
        assert!(menu.is_active());
        (editor, menu)
    }

    /// Reedline probes a menu for a partial completion as it opens, and only some of them ask for
    /// their values then. One that didn't has heard nothing: it is neither shown nor closed until
    /// it has.
    #[rstest]
    #[case::columnar(ColumnarMenu::default())]
    #[case::description(DescriptionMenu::default())]
    #[case::ide(IdeMenu::default())]
    #[case::list(ListMenu::default())]
    fn a_menu_waits_for_its_first_answer_on_each_activation(#[case] menu: impl Menu) {
        let mut editor = Editor::default();
        let mut completer = Recorder::default();
        let mut menu = SourcedMenu::abandoning(menu);

        menu.menu_event(MenuEvent::Activate(false));
        menu.can_partially_complete(true, &mut editor, &mut completer);
        assert!(completer.seen.is_empty(), "its values are said to be there");
        assert!(menu.is_active() && !menu.is_visible());
        menu.update_values(&mut editor, &mut completer);
        assert_eq!(menu.get_values().len(), 1);
        assert!(menu.is_visible());

        menu.menu_event(MenuEvent::Edit(false));
        menu.update_values(&mut editor, &mut Empty);
        assert!(menu.is_active(), "what is typed matches nothing for now");
        menu.update_values(&mut editor, &mut completer);
        assert_eq!(menu.get_values().len(), 1);

        menu.menu_event(MenuEvent::Deactivate);
        menu.menu_event(MenuEvent::Activate(false));
        assert!(menu.get_values().is_empty(), "those are of the last time");
        menu.can_partially_complete(true, &mut editor, &mut Empty);
        assert!(menu.is_active() && !menu.is_visible());
        menu.update_values(&mut editor, &mut Empty);
        assert!(!menu.is_active(), "a first empty answer closes it");
    }

    #[test]
    fn a_diff_menu_leaves_the_line_it_is_on() {
        let mut editor = Editor::default();
        editor.set_buffer("ls ".into(), UndoBehavior::CreateUndoPoint);
        editor.set_insertion_point(3);

        let line = MenuLine::default();
        let mut menu = SourcedMenu::new(
            ColumnarMenu::default().with_input_mode(reedline::InputMode::Diff),
            line.clone(),
            SourceMode::Diff,
        );

        let mut recorder = Recorder::default();
        menu.update_values(&mut editor, &mut recorder);

        assert_eq!(line.read().as_deref(), Some("ls "));
        assert_eq!(recorder.seen.as_slice(), [(String::new(), 3)]);
    }

    #[test]
    fn empty_fresh_abandons_but_pending_does_not() {
        let (mut editor, mut menu) = active_menu();
        menu.update_values(&mut editor, &mut Empty);
        assert!(!menu.is_active(), "empty fresh must abandon");

        // Edit must not relaunch an abandoned menu, even with later values.
        menu.menu_event(MenuEvent::Edit(false));
        menu.update_values(&mut editor, &mut Empty);
        assert!(!menu.is_active());
        menu.menu_event(MenuEvent::Edit(false));
        menu.update_values(&mut editor, &mut Recorder::default());
        assert!(!menu.is_active(), "only Activate may reopen");

        // Provisional emptiness is still computing, not cancel.
        struct Pending;
        impl Completer for Pending {
            fn complete(&mut self, _line: &str, _pos: usize) -> CompletionResult {
                CompletionResult::Pending
            }
        }
        let (mut editor, mut menu) = active_menu();
        menu.update_values(&mut editor, &mut Pending);
        assert!(menu.is_active());
        assert!(menu.get_values().is_empty());

        // Non-empty keeps it open.
        let (mut editor, mut menu) = active_menu();
        menu.update_values(&mut editor, &mut Recorder::default());
        assert!(menu.is_active());
        assert_eq!(menu.get_values().len(), 1);
    }

    /// A partial splice must refresh a `Diff` source against the spliced line (#19053).
    /// `Diff` is the one mode where the recorded line is the source's only view of the
    /// full buffer, so the wrapper re-evaluation is required here -- and only here.
    #[test]
    fn diff_partial_completion_refreshes_the_source_against_the_spliced_line() {
        /// Answers from the recorded line, like `NuMenuCompleter` in `Diff` mode.
        struct RecordedLineSpans {
            line: MenuLine,
            calls: usize,
        }
        impl Completer for RecordedLineSpans {
            fn complete(&mut self, _line: &str, _pos: usize) -> CompletionResult {
                self.calls += 1;
                let buffer = self.line.read().unwrap_or_default();
                let start = buffer.rfind(' ').map(|i| i + 1).unwrap_or(0);
                CompletionResult::fresh(vec![
                    Suggestion {
                        value: "rol".into(),
                        span: reedline::Span::new(start, buffer.len()),
                        ..Suggestion::default()
                    },
                    Suggestion {
                        value: "ror".into(),
                        span: reedline::Span::new(start, buffer.len()),
                        ..Suggestion::default()
                    },
                ])
            }
        }

        let mut editor = Editor::default();
        editor.set_buffer("bits r".into(), UndoBehavior::CreateUndoPoint);
        editor.set_insertion_point(6);

        let line = MenuLine::default();
        let mut menu = SourcedMenu::new(
            ColumnarMenu::default().with_input_mode(reedline::InputMode::Diff),
            line.clone(),
            SourceMode::Diff,
        );
        menu.menu_event(MenuEvent::Activate(false));
        let mut completer = RecordedLineSpans {
            line: line.clone(),
            calls: 0,
        };

        menu.update_values(&mut editor, &mut completer);
        assert_eq!(line.read().as_deref(), Some("bits r"));
        completer.calls = 0;

        assert!(
            menu.can_partially_complete(false, &mut editor, &mut completer),
            "the common prefix `o` should splice"
        );
        assert_eq!(editor.get_buffer(), "bits ro");
        assert_eq!(
            line.read().as_deref(),
            Some("bits ro"),
            "the source must see the spliced line, not the pre-splice one"
        );
        assert!(
            menu.get_values()
                .iter()
                .all(|s| s.span == reedline::Span::new(5, 7)),
            "values refreshed after the splice must span the spliced buffer, got {:?}",
            menu.get_values()
                .iter()
                .map(|s| (s.value.clone(), s.span))
                .collect::<Vec<_>>()
        );
        // The inner menu keeps `rol` and `ror` over the spliced `o`, which both
        // extend (nushell/reedline#1359), so only the wrapper asks again.
        assert_eq!(
            completer.calls, 2,
            "a Diff splice refreshes pre and wrapper post"
        );
    }

    /// Outside `Diff` reedline hands the live buffer, and the inner menu keeps
    /// its values over the spliced prefix: neither it nor the wrapper evaluates
    /// again.
    #[test]
    fn cursor_prefix_partial_completion_reuses_the_handed_line() {
        let mut editor = Editor::default();
        editor.set_buffer("bits r".into(), UndoBehavior::CreateUndoPoint);
        editor.set_insertion_point(6);

        let line = MenuLine::default();
        let mut menu = SourcedMenu::new(
            ColumnarMenu::default().with_input_mode(reedline::InputMode::CursorPrefix),
            line.clone(),
            SourceMode::Live,
        );
        menu.menu_event(MenuEvent::Activate(false));
        let mut completer = PrefixSpans { calls: 0 };

        menu.update_values(&mut editor, &mut completer);
        completer.calls = 0;

        assert!(
            menu.can_partially_complete(false, &mut editor, &mut completer),
            "the common prefix `o` should splice"
        );
        assert_eq!(editor.get_buffer(), "bits ro");
        assert_eq!(
            line.read().as_deref(),
            Some("bits ro"),
            "the recorded line stays fresh even without a re-evaluation"
        );
        assert!(
            menu.get_values()
                .iter()
                .all(|s| s.span == reedline::Span::new(5, 7)),
            "values must span the spliced buffer, got {:?}",
            menu.get_values()
                .iter()
                .map(|s| (s.value.clone(), s.span))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            completer.calls, 1,
            "a non-Diff splice pays only for the inner pre evaluation"
        );
    }

    /// Sourceless menus carry no line and keep their values over the spliced
    /// prefix, so a splicing Tab must not pay for another engine evaluation.
    #[test]
    fn abandoning_partial_completion_skips_the_third_evaluation() {
        let mut editor = Editor::default();
        editor.set_buffer("bits r".into(), UndoBehavior::CreateUndoPoint);
        editor.set_insertion_point(6);

        let mut menu = SourcedMenu::abandoning(ColumnarMenu::default());
        menu.menu_event(MenuEvent::Activate(false));
        let mut completer = PrefixSpans { calls: 0 };

        menu.update_values(&mut editor, &mut completer);
        completer.calls = 0;

        assert!(
            menu.can_partially_complete(false, &mut editor, &mut completer),
            "the common prefix `o` should splice"
        );
        assert_eq!(editor.get_buffer(), "bits ro");
        assert_eq!(
            completer.calls, 1,
            "abandoning menus must not add a wrapper evaluation"
        );
    }

    #[test]
    fn opening_probe_does_not_abandon_before_the_first_fetch() {
        // A probe told the values are current fetches nothing, so right after
        // Activate the values are empty only because the source has not run yet.
        // That probe must not close the menu; the first real fetch decides.
        let (mut editor, mut menu) = active_menu();
        menu.can_partially_complete(true, &mut editor, &mut Empty);
        assert!(
            menu.is_active(),
            "a just-opened menu with no values yet must survive the opening probe"
        );

        // The subsequent fetch is what may abandon it.
        menu.update_values(&mut editor, &mut Empty);
        assert!(!menu.is_active());
    }

    /// With quick completions off, the opening probe is the first fetch. A cancelled
    /// picker answers empty there, and the menu must close before it is painted, or
    /// the prompt keeps its indicator until the next keypress.
    #[test]
    fn opening_probe_that_fetches_empty_abandons() {
        let (mut editor, mut menu) = active_menu();
        menu.can_partially_complete(false, &mut editor, &mut Empty);
        assert!(!menu.is_active());
    }
}
