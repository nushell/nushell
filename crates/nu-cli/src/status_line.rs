//! The REPL's status line: a row under the line being edited that says what is wrong with the
//! line, or else what the line does not already say: what comes next, what it hands on and, for
//! a line of const commands, its value. It is drawn under the text it is about.

mod faults;

use crate::{
    completions::{
        catch_completion_panic,
        declared::{HighlightCatalog, extern_help_of},
        host::{self, LatestSlot},
        on_demand::{OnDemand, Wait, with_modules},
    },
    signature_help::{SignatureLabel, find_active_call, in_closure_params},
    syntax_highlight::{LineParseCache, ParsedHighlight},
};
pub(crate) use faults::Faults;
use nu_ansi_term::{Color, Style};
use nu_color_config::{StyleComputer, get_shape_color};
use nu_completion::{ActiveSlot, CallHelp, Declarations, ReadingHelp, SlotSummary, Stop};
use nu_parser::{
    TokenContents,
    cursor::{self, Wants, find_flag, pending_flag_value},
    flow::Flow,
    lex,
};
use nu_protocol::{
    Config, Flag, OptionalValue, PipelineData, Signature, Span, StatusLineConfig, SyntaxShape,
    Type, Value,
    ast::{
        Argument, Block, Call, Expr, Expression, FlagRef, Pipeline, PipelineElement, Slot,
        Traverse, path_at,
    },
    engine::{EngineState, Stack, StateDelta, StateWorkingSet},
    eval_const::eval_const_subexpression,
};
use nu_utils::strip_ansi_unlikely;
use reedline::{Prompt, PromptEditMode, PromptHelixMode, PromptViMode};
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// How long a paint waits for a const preview before interrupting it.
const PREVIEW_BUDGET: Duration = Duration::from_millis(25);

/// The most graphemes of a preview kept: more than a row of `u16::MAX`
/// columns, the widest a terminal reports, so `render` still decides where
/// the ellipsis goes.
const PREVIEW_GRAPHEMES: usize = u16::MAX as usize;

/// Between the signature, its description and the preview.
const GAP: &str = "   ";

/// Ahead of the status, to set it apart from output.
const INDENT: &str = "  ";

/// The most choices the status line spells out; past them it names the slot, as the menu lists
/// them.
const MAX_CHOICES: usize = 3;

/// The longest form of a word that the status line spells out; a longer one leaves no room for
/// what the word is.
const MAX_FORM: usize = 24;

type Segments = Vec<(Style, String)>;

/// The [`reedline::StatusLine`] of the REPL, built for each prompt.
pub(crate) struct NuStatusLine {
    engine_state: Arc<EngineState>,
    /// Where the completion modules come from that a line is read with once it names them.
    on_demand: Option<Arc<OnDemand>>,
    parse_cache: LineParseCache,
    config: StatusLineConfig,
    styles: StatusStyles,
    preview: ConstPreview,
    faults: Faults,
}

/// How the parts of the status line are drawn.
pub(crate) struct StatusStyles {
    /// Everything but what the styles below pick out.
    pub(crate) text: Style,
    /// The parameter the cursor is on.
    pub(crate) active: Style,
    /// An error, which takes the whole row.
    pub(crate) error: Style,
    /// The type of the parameter the cursor is on.
    pub(crate) types: Style,
}

impl StatusStyles {
    /// The status line drawn in `text`, with the parameter the cursor is on
    /// in bold and underlined, and errors in `error`.
    pub(crate) fn new(text: Style, error: Style) -> Self {
        let active = text.bold().underline();
        Self {
            text,
            active,
            error,
            types: active,
        }
    }

    fn with_types(self, types: Style) -> Self {
        Self {
            types: types.foreground.map_or(self.active, |c| self.active.fg(c)),
            ..self
        }
    }

    /// The color of the status line when `color_config.status_line` is not set: blue, apart
    /// from the dark gray of `hints`, so that the two are not taken for each other.
    pub(crate) const DEFAULT_COLOR: Color = Color::Blue;

    fn default_text() -> Style {
        Style::new().fg(Self::DEFAULT_COLOR)
    }

    /// The styles `color_config` sets: `status_line`, `status_line_error`, and
    /// `status_line_type`, whose color is `shape_type`'s when it is not set, so that a type has
    /// one color in the line and under it.
    pub(crate) fn from_config(config: &Config, style_computer: &StyleComputer) -> Self {
        // Like `hints` closures, these only get `null` passed in.
        let nothing = Value::nothing(Span::unknown());
        let pick = |key: &str, fallback: Style| {
            if config.color_config.contains_key(key) {
                style_computer.compute(key, &nothing)
            } else {
                fallback
            }
        };
        let err = style_computer.compute("status_line_error", &nothing);
        let types = pick("status_line_type", get_shape_color("shape_type", config));
        Self::new(pick("status_line", Self::default_text()), err).with_types(types)
    }

    /// The style of the plain text, for what is drawn like the status line.
    pub(crate) fn text_style(engine_state: &EngineState, stack: &Stack, config: &Config) -> Style {
        Self::from_config(config, &StyleComputer::from_config(engine_state, stack)).text
    }
}

fn is_auto_pair_tail(tail: &str) -> bool {
    !tail.is_empty()
        && tail
            .bytes()
            .all(|b| matches!(b, b')' | b']' | b'}' | b'"' | b'\'' | b'`'))
}

fn is_empty_pair_at(line: &str, pos: usize) -> bool {
    let b = line.as_bytes();
    let pair = (pos > 0 && pos < b.len()).then(|| (b[pos - 1], b[pos]));
    matches!(
        pair,
        Some((b'(', b')') | (b'[', b']') | (b'{', b'}'))
            | Some((b'"', b'"') | (b'\'', b'\'') | (b'`', b'`'))
    )
}

/// `line` without the closing delimiters that auto-pairs put after the cursor, where they
/// hold nothing yet or an error reaches them: what `(1 + )` lacks is still to be typed.
fn effective_line<'a>(
    cache: &LineParseCache,
    engine_state: &EngineState,
    line: &'a str,
    pos: usize,
) -> &'a str {
    let (before, tail) = line.split_at(pos);
    if !is_auto_pair_tail(tail) {
        return line;
    }
    let unfinished = || {
        let parsed = cache.parsed(engine_state, line);
        let cursor = parsed.global_span_offset + pos;
        parsed.errors.iter().any(|error| error.span().end >= cursor)
    };
    if is_empty_pair_at(line, pos) || unfinished() {
        before
    } else {
        line
    }
}

/// A line, and the place in it the status is about.
struct Place<'a> {
    line: &'a str,
    /// The cursor, a byte offset of `line`.
    pos: usize,
    engine_state: &'a EngineState,
    parsed: &'a ParsedHighlight,
    working_set: &'a StateWorkingSet<'a>,
    /// What the cursor is at.
    wants: &'a Wants<'a>,
    /// The word the cursor is in, or the empty one that it would begin.
    word: Span,
    /// What may come at the cursor, in a call of a declared external.
    extern_help: Option<CallHelp>,
}

impl Place<'_> {
    /// What `about` makes of the cursor at `pos` in `line`, which `parsed` is the parse of.
    fn read<T>(
        engine_state: &EngineState,
        parsed: &ParsedHighlight,
        line: &str,
        pos: usize,
        about: impl FnOnce(&Place) -> T,
    ) -> T {
        let working_set = parsed.working_set(engine_state);
        let offset = parsed.global_span_offset;
        let span = Span::new(offset, offset + line.len());
        let site = cursor::analyze(&working_set, &parsed.block, span, offset + pos);
        about(&Place {
            line,
            pos,
            engine_state,
            parsed,
            working_set: &working_set,
            wants: &site.wants,
            word: site.replace,
            extern_help: extern_help_of(&site.wants, &working_set, offset + pos, offset),
        })
    }

    fn offset(&self) -> usize {
        self.parsed.global_span_offset
    }

    /// The cursor, as the spans of the parse count.
    fn cursor(&self) -> usize {
        self.offset() + self.pos
    }

    fn global(&self, start: usize, end: usize) -> Span {
        Span::new(self.offset() + start, self.offset() + end)
    }

    fn before_cursor(&self) -> &str {
        &self.line[..self.pos]
    }
}

impl reedline::StatusLine for NuStatusLine {
    fn status(&mut self, line: &str, pos: usize, columns: u16, use_ansi_coloring: bool) -> String {
        let pos = line.floor_char_boundary(pos);
        let engine_state =
            with_modules(self.on_demand.as_ref(), &self.engine_state, line, Wait::No);
        let line = effective_line(&self.parse_cache, &engine_state, line, pos);
        if line.trim().is_empty() {
            // The REPL highlights the empty line first, which replaces the
            // cached parse. This covers callers that skip the highlighter.
            self.preview.last = None;
            return String::new();
        }

        let parsed = self.parse_cache.parsed(&engine_state, line);
        let offset = parsed.global_span_offset;
        let fault = (self.config.errors)
            .then(|| self.faults.at(&engine_state, line, pos))
            .flatten();
        let (segments, anchor) = match fault {
            Some(fault) => (
                vec![(self.styles.error, format!("✗ {}", fault.note))],
                fault.span.start.saturating_sub(offset),
            ),
            None => {
                let (mut segments, mut anchor) =
                    Place::read(&engine_state, &parsed, line, pos, |place| {
                        self.help(place, columns)
                    });
                if self.config.preview
                    && !parsed.skipped_module_load
                    && let working_set = parsed.working_set(&engine_state)
                    && let Some(value) = self.preview.preview(&parsed, &working_set, &engine_state)
                {
                    if segments.is_empty() {
                        anchor = 0;
                    }
                    push_part(&mut segments, self.styles.text, format!("= {value}"));
                }
                (segments, anchor)
            }
        };
        if segments.is_empty() {
            return String::new();
        }
        let lead = self.column_of(line, anchor, columns);
        render(&segments, lead, columns, use_ansi_coloring)
    }
}

impl NuStatusLine {
    /// A status line over `engine_state` that reads the line from the parse
    /// the highlighter keeps in `parse_cache`.
    pub(crate) fn new(
        engine_state: Arc<EngineState>,
        stack: Arc<Stack>,
        parse_cache: LineParseCache,
        config: StatusLineConfig,
        styles: StatusStyles,
    ) -> Self {
        Self {
            faults: Faults::new(engine_state.clone(), stack, parse_cache.clone()),
            engine_state,
            on_demand: None,
            parse_cache,
            config,
            styles,
            preview: ConstPreview::default(),
        }
    }

    /// Describe each line with the completion modules it names, from `on_demand`, once they
    /// land.
    #[must_use]
    pub(crate) fn loading_on_demand(mut self, on_demand: Arc<OnDemand>) -> Self {
        self.on_demand = Some(on_demand);
        self
    }

    /// What finds the faults that this says, and the style they are said in, for the highlighter
    /// to mark the words at fault in it.
    pub(crate) fn faults(&self) -> Option<(Faults, Style)> {
        (self.config.errors).then(|| (self.faults.clone(), self.styles.error))
    }

    /// What the call at the cursor takes next or the pipeline hands on, and where in the line
    /// that belongs.
    fn help(&self, place: &Place, columns: u16) -> (Segments, usize) {
        let before = place.before_cursor();
        let anchor = match before.strip_suffix(['|', ';']) {
            Some(ended) => ended.len(),
            None => (place.word.start.saturating_sub(place.offset())).min(place.pos),
        };
        let (block, working_set) = (&place.parsed.block, place.working_set);
        // The last character typed before the cursor.
        let Some(search) = (before.trim_end().len().checked_sub(1)).map(|at| place.offset() + at)
        else {
            return (vec![], anchor);
        };
        // While a command's name is typed the menu offers commands: what the call takes and
        // gives is said once a word follows the name. A condition that has begun is the menu's
        // as well, which says what may come next in it.
        if find_active_call(block, working_set, search, true).is_some_and(|active| {
            let condition = |arg: &Expression| matches!(arg.expr, Expr::RowCondition(_));
            (active.in_head && place.cursor() <= active.call.head.end)
                || active.positional_at(place.cursor()).is_some_and(condition)
        }) {
            return (vec![], anchor);
        }
        if self.config.signature {
            let segments = self.signature(place, search, columns);
            if !segments.is_empty() {
                return (segments, anchor);
            }
        }
        if self.config.output_type
            && let Some((element, ty)) = output_type(block, working_set, search)
        {
            return (
                vec![(self.styles.text, format!("→ {ty}"))],
                element.start.saturating_sub(place.offset()),
            );
        }
        (vec![], anchor)
    }

    /// The screen column that `anchor`, a byte offset of `line`, is drawn at.
    fn column_of(&self, line: &str, anchor: usize, columns: u16) -> usize {
        let before = &line[..line.floor_char_boundary(anchor)];
        let prompt = crate::NushellPrompt::shared(self.engine_state.prompt_state.clone());
        let (margin, row) = match before.rsplit_once('\n') {
            Some((_, row)) => (prompt.render_prompt_multiline_indicator().into_owned(), row),
            None => {
                let mode = match self.engine_state.get_config().edit_mode {
                    nu_protocol::EditBindings::Vi => PromptEditMode::Vi(PromptViMode::Insert),
                    nu_protocol::EditBindings::Helix => {
                        PromptEditMode::Helix(PromptHelixMode::Insert)
                    }
                    nu_protocol::EditBindings::Emacs => PromptEditMode::Emacs,
                };
                let left = prompt.render_prompt_left();
                let margin = format!("{left}{}", prompt.render_prompt_indicator(mode));
                (margin, before)
            }
        };
        visual_column(&margin, row, columns)
    }

    /// A parameter as written in a signature, `<name>`, `(name)` or `-t <shape>`, in the active
    /// style and with its type before the closing bracket, unless that is its name.
    fn typed_slot(&self, slot: &str, ty: Option<&str>) -> Segments {
        let active = self.styles.active;
        let (open, close) = slot.split_at(slot.char_indices().next_back().map_or(0, |(at, _)| at));
        let name = open.trim_start_matches([' ', '[', '=', '<', '(', '{', '.']);
        let mut segments = vec![(active, open.to_owned())];
        // A choice of more values than the line spells out is the menu's to list.
        if let Some(ty) =
            ty.filter(|ty| !ty.is_empty() && *ty != name && ty.matches('|').count() < MAX_CHOICES)
        {
            segments.push((active, ": ".to_owned()));
            segments.extend(type_parts(ty, self.styles.types, active));
        }
        segments.push((active, close.to_owned()));
        segments
    }

    /// As many of `parts` as the row holds, the first in any case, and `description` where it
    /// fits after all of them.
    fn fit(&self, mut parts: Vec<Segments>, description: Option<&str>, columns: u16) -> Segments {
        let text = self.styles.text;
        let budget = usize::from(columns).saturating_sub(INDENT.len() + 1);
        let width = |part: &Segments| {
            part.iter()
                .map(|(_, s)| shown_text(s).width())
                .sum::<usize>()
        };
        let mut total: usize = parts.iter().map(|part| 1 + width(part)).sum::<usize>() - 1;
        let description = description
            .and_then(|description| description.lines().next().map(first_sentence))
            .filter(|first| !first.is_empty() && total + GAP.len() + first.width() <= budget);
        let cut = total > budget && parts.len() > 1;
        if cut {
            total += " …".width();
            while total > budget
                && parts.len() > 1
                && let Some(last) = parts.pop()
            {
                total -= 1 + width(&last);
            }
        }
        let mut segments = parts.join(&(text, " ".to_owned()));
        if cut {
            segments.push((text, " …".to_owned()));
        }
        if let Some(description) = description {
            push_part(&mut segments, text.italic(), description.to_owned());
        }
        segments
    }

    /// What the call around `search` takes at the cursor and after it, or what is handed on to
    /// the next one.
    fn signature(&self, place: &Place, search: usize, columns: u16) -> Segments {
        if let Some(help) = &place.extern_help {
            return self.extern_signature(help, place, columns);
        }
        let (block, working_set, cursor) = (&place.parsed.block, place.working_set, place.cursor());
        let active = find_active_call(block, working_set, search, true);
        // Nothing is known of what the arguments of an external are for.
        if external_around(block, working_set, search).is_some_and(|external| {
            (active.as_ref()).is_none_or(|active| active.call.span().contains_span(external))
        }) {
            return vec![];
        }
        let typed = place.before_cursor().trim_end();
        if typed.ends_with('|') && !typed.ends_with("||") {
            return handed_on(block, working_set, search)
                .and_then(|ty| self.shape(&ty, false))
                .unwrap_or_default();
        }
        let Some(active) = active else { return vec![] };
        let decl = working_set.get_decl(active.call.decl_id);
        if decl.as_extern().is_some() {
            return vec![];
        }

        let signature = decl.signature();
        let typing_flag = matches!(
            place.wants,
            Wants::Call { call, slot: Slot::FlagName | Slot::FlagValue(_), .. }
                if std::ptr::eq(*call, active.call)
        );
        if active.in_flag(working_set, cursor) || typing_flag {
            let flag = flag_at(active.call, working_set, &signature, cursor);
            let Some((ty, flag)) = flag.and_then(|flag| {
                let ty = flag.arg.as_ref().and_then(shape_label)?;
                Some((ty, flag))
            }) else {
                return vec![];
            };
            let ty = type_parts(&ty, self.styles.types, self.styles.active);
            return self.fit(vec![ty], Some(&flag.desc), columns);
        }
        let index = active.positionals_before(cursor);
        if let Some(arg) = active.positional_at(cursor) {
            match &arg.expr {
                Expr::Keyword(_) => return vec![],
                Expr::Closure(_) | Expr::Block(_) => {
                    let open = !working_set.get_span_contents(arg.span).ends_with(b"}");
                    let rows = (open || cursor < arg.span.end)
                        .then(|| rows_into(block, working_set, active.call.head.start))
                        .flatten();
                    return rows.map_or(vec![], |rows| self.given_to_closure(&rows));
                }
                _ => {}
            }
        }
        if index > signature.required_positional.len() + signature.optional_positional.len() {
            return vec![];
        }

        let label = SignatureLabel::new(&signature);
        let Some((slot, rest)) = label
            .positional_part(index)
            .and_then(|at| label.parts.get(at..)?.split_first())
        else {
            return vec![];
        };
        let parameter = signature.get_positional(index);
        let ty = parameter.and_then(|parameter| shape_label(&parameter.shape));
        let mut parts = vec![self.typed_slot(slot, ty.as_deref())];
        parts.extend(rest.iter().map(|part| self.plain(part)));
        let description = parameter.map(|parameter| parameter.desc.as_str());
        self.fit(parts, description, columns)
    }

    fn plain(&self, part: &str) -> Segments {
        vec![(self.styles.text, part.to_owned())]
    }

    /// What may come next in the call of an external, by the readings of its declarations that
    /// the words typed so far leave.
    fn extern_signature(&self, help: &CallHelp, place: &Place, columns: u16) -> Segments {
        // After a word that the command has no place for, neither is known to have the next.
        if help.stray.as_ref().is_some_and(|stray| !stray.option) {
            return vec![];
        }
        // The name of a command is the menu's until it is written out.
        let names_a_command = |reading: &ReadingHelp| match &reading.active {
            ActiveSlot::Subcommand { .. } => true,
            ActiveSlot::Positional(slot) => slot.shape == "command",
            ActiveSlot::Sequence { expected, .. } => expected.iter().any(|it| it == "<command>"),
            _ => false,
        };
        if place.word.start < place.cursor() && help.readings.iter().any(names_a_command) {
            return vec![];
        }
        let route = help.route.join(" ");
        let has_flags = (help.route.first()).is_some_and(|head| {
            let family = HighlightCatalog(place.working_set).family(head);
            (family.iter()).any(|decl| decl.name == route && decl.flags().next().is_some())
        });
        let is_choice = |r: &&ReadingHelp| matches!(r.active, ActiveSlot::Subcommand { .. });
        let choosing = help.readings.iter().any(|reading| is_choice(&reading));
        // What the command does, when the readings left agree on it.
        let does = help
            .readings
            .first()
            .map(|first| first.description.as_str());
        let does = does.filter(|does| {
            !choosing
                && help
                    .readings
                    .iter()
                    .all(|reading| reading.description == *does)
        });

        let mut said: Vec<(Vec<Segments>, Option<&str>)> = Vec::new();
        for reading in help.readings.iter().filter(|r| !choosing || is_choice(r)) {
            let Some((slot, description)) = self.extern_slot(reading, has_flags) else {
                continue;
            };
            let mut parts = slot;
            parts.extend(
                reading
                    .remaining
                    .iter()
                    .map(|slot| self.plain(&slot_text(slot))),
            );
            let covers = |a: &[Segments], b: &[Segments]| shared(a, b) == b.len();
            if !said.iter().any(|(other, _)| covers(other, &parts)) {
                said.retain(|(other, _)| !covers(&parts, other));
                said.push((parts, description.filter(|said| !said.is_empty()).or(does)));
            }
        }
        // The readings left are said as far as they agree; where they part, the menu tells them
        // apart.
        let Some(((first, description), others)) = said.split_first() else {
            return vec![];
        };
        let mut parts = first.clone();
        if let Some(agreed) = others.iter().map(|(other, _)| shared(first, other)).min() {
            if agreed > 0 {
                parts.truncate(agreed);
                parts.push(self.plain("…"));
            } else {
                parts.push(self.plain(&format!("│ +{} more", others.len())));
            }
        }
        self.fit(parts, *description, columns)
    }

    /// The slot of an external that the cursor is in, and what its declaration says of it.
    fn extern_slot<'h>(
        &self,
        reading: &'h ReadingHelp,
        has_flags: bool,
    ) -> Option<(Vec<Segments>, Option<&'h str>)> {
        let StatusStyles {
            text,
            active,
            types,
            ..
        } = self.styles;
        Some(match &reading.active {
            ActiveSlot::Positional(slot) => (
                vec![self.typed_slot(&slot_text(slot), Some(&slot.shape))],
                slot.description.as_deref(),
            ),
            ActiveSlot::FlagValue {
                spelling,
                shape,
                description,
                optional,
            } => {
                let named = if shape.is_empty() { "value" } else { shape };
                let value = match optional {
                    Some(OptionalValue::Attached) => format!("[=({named})]"),
                    Some(OptionalValue::Next) => format!(" [<{named}>]"),
                    None => format!(" <{named}>"),
                };
                let mut segments = self.plain(spelling);
                segments.push((active, value));
                (vec![segments], description.as_deref())
            }
            ActiveSlot::Sequence {
                slot_name,
                shape,
                expected,
                form,
                active: next,
                description,
            } => {
                let long = form.iter().map(|written| written.text.len()).sum::<usize>() > MAX_FORM;
                let segments = if long {
                    self.typed_slot(&format!("<{slot_name}>"), Some(shape))
                } else if !form.is_empty() {
                    // How the word is written, the parts that may come next standing out.
                    let mut segments = self.plain(&format!("{slot_name}: "));
                    segments.extend(form.iter().map(|written| {
                        let is_next = written.part.is_some_and(|part| next.contains(&part));
                        (if is_next { active } else { text }, written.text.clone())
                    }));
                    segments
                } else if expected.len() > MAX_CHOICES {
                    // The menu lists the choices; the status line names the slot.
                    self.typed_slot(&format!("<{slot_name}>"), Some(shape))
                } else {
                    let mut segments = vec![(active, format!("{slot_name}: "))];
                    segments.extend(type_parts(&expected.join(" | "), types, active));
                    segments
                };
                (vec![segments], description.as_deref())
            }
            ActiveSlot::Body {
                slot_name,
                description,
                ..
            } => (
                vec![
                    self.plain(slot_name),
                    vec![(active, "...(arguments)".to_owned())],
                ],
                description.as_deref(),
            ),
            ActiveSlot::Subcommand { choices } if !choices.is_empty() => {
                (vec![vec![(active, "<subcommand>".to_owned())]], None)
            }
            // An option being typed: the menu lists them, and the line shows where they stand
            // among the positionals still to come.
            ActiveSlot::OptionName if has_flags => {
                (vec![vec![(active, "[options]".to_owned())]], None)
            }
            ActiveSlot::None if reading.remaining.is_empty() && has_flags => {
                (vec![self.plain("[options]")], None)
            }
            _ => return None,
        })
    }

    fn given_to_closure(&self, rows: &Type) -> Segments {
        let Some(shape) = self.shape(rows, true) else {
            return vec![];
        };
        let mut segments = vec![
            (self.styles.types, "$in".to_owned()),
            (self.styles.text, ": ".to_owned()),
        ];
        segments.extend(shape);
        segments
    }

    /// `ty`, or with `row` what one row of it is, with the names of its columns alone.
    fn shape(&self, ty: &Type, row: bool) -> Option<Segments> {
        let around = self.styles.text;
        let (kind, columns) = match ty {
            Type::Table(columns) => (if row { "record" } else { "table" }, columns),
            Type::Record(columns) => ("record", columns),
            Type::Any | Type::Nothing => return None,
            Type::List(inner) if matches!(**inner, Type::Any) => return None,
            Type::List(inner) if row => return self.shape(inner, false),
            ty => return Some(type_parts(&ty.to_string(), self.styles.types, around)),
        };
        if columns.is_empty() {
            return None;
        }
        let names: Vec<_> = columns.iter().map(|(name, _)| name.as_str()).collect();
        Some(vec![
            (self.styles.types, kind.to_owned()),
            (around, format!("<{}>", names.join(", "))),
        ])
    }
}

fn slot_text(slot: &SlotSummary) -> String {
    match (slot.rest, slot.optional) {
        (true, _) => format!("...({})", slot.name),
        (false, true) => format!("({})", slot.name),
        (false, false) => format!("<{}>", slot.name),
    }
}

/// How many parts `a` and `b` start with that read the same.
fn shared(a: &[Segments], b: &[Segments]) -> usize {
    let text = |part: &Segments| part.iter().map(|(_, s)| s.as_str()).collect::<String>();
    (a.iter().zip(b))
        .take_while(|(a, b)| text(a) == text(b))
        .count()
}

/// The pipelines of the innermost block around `pos`, up to the one at `pos` or the last before it.
fn pipelines_to<'a>(
    block: &'a Block,
    working_set: &'a StateWorkingSet,
    pos: usize,
) -> Option<(&'a [Pipeline], &'a [PipelineElement])> {
    let pipelines = &innermost_block(block, working_set, pos).pipelines;
    let at = pipelines.iter().rposition(|pipeline| {
        (pipeline.elements.first()).is_some_and(|element| element.expr.span.start <= pos)
    })?;
    Some((&pipelines[..=at], &pipelines[at].elements))
}

/// What the pipeline hands on at the `|` at `pos`: the type that what comes before it gives.
fn handed_on(block: &Block, working_set: &StateWorkingSet, pos: usize) -> Option<Type> {
    let (pipelines, elements) = pipelines_to(block, working_set, pos)?;
    let given = elements.iter().filter(|e| e.expr.span.end <= pos).count();
    Flow::new(working_set).flowing_into(pipelines, given)
}

/// The rows piped into the call whose name starts at `head`, when their columns are known.
fn rows_into(block: &Block, working_set: &StateWorkingSet, head: usize) -> Option<Type> {
    let (pipelines, elements) = pipelines_to(block, working_set, head)?;
    let at = (elements.iter()).position(|element| element.expr.span.contains(head))?;
    (Flow::new(working_set).flowing_into(pipelines, at))
        .filter(|rows| !rows.own_columns().is_empty())
}

/// How a shape reads in the status line: not at all when it takes anything.
pub(crate) fn shape_label(shape: &SyntaxShape) -> Option<String> {
    Some(match shape {
        SyntaxShape::Any | SyntaxShape::Nothing | SyntaxShape::MathExpression => return None,
        SyntaxShape::OneOf(shapes) => {
            let mut choices = Vec::new();
            for choice in shapes.iter().filter_map(shape_label) {
                if !choices.contains(&choice) {
                    choices.push(choice);
                }
            }
            return (!choices.is_empty()).then(|| choices.join(" | "));
        }
        SyntaxShape::Keyword(_, inner) => return shape_label(inner),
        SyntaxShape::Closure(_) => "closure".to_owned(),
        SyntaxShape::RowCondition => "condition".to_owned(),
        SyntaxShape::Record(_) => "record".to_owned(),
        SyntaxShape::Table(_) => "table".to_owned(),
        SyntaxShape::List(inner) => {
            shape_label(inner).map_or_else(|| "list".into(), |i| format!("list<{i}>"))
        }
        shape => shape.to_string(),
    })
}

/// The flag at `cursor`, or the one that awaits its value there.
fn flag_at(
    call: &Call,
    working_set: &StateWorkingSet,
    signature: &Signature,
    cursor: usize,
) -> Option<Flag> {
    let on_flag = call.arguments.iter().find_map(|arg| match arg {
        Argument::Named((long, short, _)) if arg.span().touches(cursor) => {
            find_flag(signature, FlagRef::from_named(long, short.as_ref()))
        }
        _ => None,
    });
    on_flag
        .or_else(|| find_flag(signature, pending_flag_value(call, working_set, cursor)?))
        .cloned()
}

/// `ty` with its names in `types` and what is around them in `around`.
pub(crate) fn type_parts(ty: &str, types: Style, around: Style) -> Segments {
    let mut parts: Segments = Vec::new();
    for c in ty.chars() {
        let style = if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
            types
        } else {
            around
        };
        match parts.last_mut() {
            Some((last, text)) if *last == style => text.push(c),
            _ => parts.push((style, c.to_string())),
        }
    }
    parts
}

/// Append `part` after a gap, or first when nothing is there yet.
fn push_part(segments: &mut Segments, style: Style, part: String) {
    if !segments.is_empty() {
        segments.push((style, GAP.to_string()));
    }
    segments.push((style, part));
}

/// The innermost external call around `pos`. The parameters of a closure being typed read as one.
fn external_around(block: &Block, working_set: &StateWorkingSet, pos: usize) -> Option<Span> {
    let path = path_at(block, working_set, pos);
    if (path.iter()).any(|(_, expr)| in_closure_params(expr, working_set, pos)) {
        return None;
    }
    path.into_iter().rev().find_map(|(_, expr)| {
        (matches!(expr.expr, Expr::ExternalCall(..)) && expr.span.contains(pos))
            .then_some(expr.span)
    })
}

/// The innermost closure, block or subexpression around `pos`, or `block`. On its brackets `pos`
/// is outside, as it is for [`find_active_call`], so a cursor after the `}` of
/// `update name {|r| $r.name | str upcase }` shows the type of `update`.
/// A row condition is not a block here: `where size > 1kb` shows the type
/// of `where`, not `bool`.
fn innermost_block<'a>(
    block: &'a Block,
    working_set: &'a StateWorkingSet,
    pos: usize,
) -> &'a Block {
    path_at(block, working_set, pos)
        .into_iter()
        .rev()
        .find_map(|(_, expr)| {
            let (Expr::Block(id) | Expr::Closure(id) | Expr::Subexpression(id)) = &expr.expr else {
                return None;
            };
            // A block can have no brackets, as the value of `let x = [1 2] | math
            // sum` does, and a block still being typed has no closing one yet.
            let text = working_set.get_span_contents(expr.span);
            let closing = match text.first() {
                Some(b'{') => Some(b'}'),
                Some(b'(') => Some(b')'),
                _ => None,
            };
            let on_bracket = closing.is_some_and(|closing| {
                pos == expr.span.start
                    || (text.len() > 1 && text.last() == Some(&closing) && pos + 1 == expr.span.end)
            });
            (expr.span.contains(pos) && !on_bracket).then(|| working_set.get_block(*id).as_ref())
        })
        .unwrap_or(block)
}

/// The pipeline element at `pos` (or the last one before it) in
/// the innermost closure, block or subexpression around `pos`, and its type, if the parser
/// knows more than `any`, with its columns where they are known. None after a `;` that ends the pipeline: nothing
/// flows into the next one. A newline doesn't end it here, as a `|` on the
/// next line continues it.
fn output_type(block: &Block, working_set: &StateWorkingSet, pos: usize) -> Option<(Span, Type)> {
    let (pipelines, elements) = pipelines_to(block, working_set, pos)?;
    let at = (elements.iter()).rposition(|element| element.expr.span.start <= pos)?;
    let Span { start, end } = elements[at].expr.span;
    if end <= pos {
        // Lexed, so a `;` in a comment or a redirection's file name is not one.
        let after = working_set.get_span_contents(Span::new(end, pos + 1));
        let (tokens, _) = lex(after, end, &[], &[], true);
        if tokens
            .iter()
            .any(|token| token.contents == TokenContents::Semicolon)
        {
            return None;
        }
    }
    match Flow::new(working_set).flowing_into(pipelines, at + 1)? {
        Type::Any | Type::Nothing | Type::OneOf(_) => None,
        Type::List(inner) if matches!(*inner, Type::Any) => None,
        ty => Some((Span::new(start, end), ty)),
    }
}

/// The first sentence of `text`: up to a `. ` before a capital letter.
fn first_sentence(text: &str) -> &str {
    let end = (text.match_indices(". "))
        .find(|(at, _)| text[at + 2..].starts_with(|c: char| c.is_uppercase()))
        .map_or(text.len(), |(at, _)| at);
    &text[..end]
}

/// The screen column that `row` ends at after the last line of `margin`, on a terminal `width`
/// columns wide, as reedline paints it: with tab stops of 8 columns, control bytes as `^A`, and
/// a wide character that doesn't fit on the next row.
fn visual_column(margin: &str, row: &str, width: u16) -> usize {
    let columns = usize::from(width);
    if columns == 0 {
        return 0;
    }
    let margin = margin.rsplit(['\n', '\r']).next().unwrap_or_default();
    let margin = strip_ansi_unlikely(margin);
    let mut column = 0;
    for grapheme in margin.graphemes(true).chain(row.graphemes(true)) {
        let width = if grapheme == "\t" {
            8 - column % 8
        } else if grapheme.chars().all(char::is_control) {
            grapheme
                .chars()
                .map(|c| if c.is_ascii() { 2 } else { 4 })
                .sum()
        } else {
            grapheme.width()
        };
        let wraps = grapheme != "\t" && width > 1 && column + width > columns;
        column = if wraps { width } else { column + width } % columns;
    }
    column
}

/// Draws `segments` from column `lead`, or as far to the left of it as they need, cut to fit in
/// `columns` with an ellipsis, so the status line stays on one row. Styles apply only with `use_ansi_coloring`, and
/// escapes the text carries itself, as a preview of `ansi red` does, are
/// dropped: the row draws its own styles only. Control characters show as
/// [`shown_text`] writes them, so the width is the width of what shows.
fn render(
    segments: &[(Style, String)],
    lead: usize,
    columns: u16,
    use_ansi_coloring: bool,
) -> String {
    let segments: Vec<_> = segments
        .iter()
        .map(|(style, text)| (style, shown_text(text)))
        .collect();
    // Measured grapheme by grapheme, as the loop below cuts and reedline
    // draws: the width of a whole string can be less, as for lam-alef.
    let total: usize = segments
        .iter()
        .flat_map(|(_, text)| text.graphemes(true))
        .map(UnicodeWidthStr::width)
        .sum();
    let lead = lead
        .min(usize::from(columns).saturating_sub(total))
        .max(INDENT.len());
    // The full width: reedline moves the cursor after drawing the row, so text
    // filling it exactly wraps onto nothing.
    let limit = usize::from(columns).saturating_sub(lead);
    let budget = if total > limit {
        limit.saturating_sub(1)
    } else {
        limit
    };

    let mut out = " ".repeat(lead);
    let mut used = 0;
    for (style, text) in segments {
        let mut piece = String::new();
        let mut cut = false;
        for grapheme in text.graphemes(true) {
            let width = grapheme.width();
            if used + width > budget {
                cut = true;
                break;
            }
            used += width;
            piece.push_str(grapheme);
        }
        if cut {
            piece.push('…');
        }
        if use_ansi_coloring {
            out.push_str(&style.paint(piece).to_string());
        } else {
            out.push_str(&piece);
        }
        if cut {
            break;
        }
    }
    out
}

/// `text` as the status line shows it: ANSI escapes dropped, and the other
/// control characters written the way a nushell string escapes them.
fn shown_text(text: &str) -> String {
    strip_ansi_unlikely(&one_line(text)).into_owned()
}

/// `text` on one row: line breaks and tabs shown as `\n`, `\r` and `\t`, and
/// every other control character but `ESC` and `BEL` as its `\u{..}` escape,
/// as `\u{7f}` for DEL. reedline would draw these as `^?` or `M-^E`, wider
/// than `render` measures them. `ESC` and `BEL` are left for
/// [`strip_ansi_unlikely`], which drops the sequences they start and end, as
/// an OSC 8 link ending in `BEL`, and drops a `BEL` of its own.
fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\x1b' | '\x07' => out.push(c),
            c if c.is_control() => out.extend(c.escape_unicode()),
            c => out.push(c),
        }
    }
    out
}

/// Evaluates lines built only from const commands, off the REPL thread, so a
/// slow one doesn't stall the keystroke that asked for it. A paint waits
/// `budget` for the value, then interrupts the evaluation: iterating a range
/// stops there, as in `1..10000000000 | math sum`. A command that doesn't
/// check for interrupts keeps running, and no other line is evaluated until
/// it ends.
struct ConstPreview {
    /// How long a paint waits for the value: [`PREVIEW_BUDGET`].
    budget: Duration,
    /// The engine state previewed with last, and a copy of it with an interrupt of its own.
    engine_state: Option<(Arc<EngineState>, Arc<EngineState>)>,
    slot: LatestSlot,
    /// The last parsed block asked about and its preview, compared by
    /// [`Arc::ptr_eq`] so cursor moves on the same parse reuse it while
    /// edits or clear/paste re-evaluate.
    last: Option<(Arc<Block>, Option<String>)>,
}

impl Default for ConstPreview {
    fn default() -> Self {
        Self {
            budget: PREVIEW_BUDGET,
            engine_state: None,
            slot: LatestSlot::new("status line preview"),
            last: None,
        }
    }
}

impl ConstPreview {
    /// The value of `parsed` when it is built from const commands and
    /// evaluates within the budget.
    fn preview(
        &mut self,
        parsed: &ParsedHighlight,
        working_set: &StateWorkingSet,
        engine_state: &Arc<EngineState>,
    ) -> Option<String> {
        if let Some((last_block, preview)) = &self.last
            && Arc::ptr_eq(last_block, &parsed.block)
        {
            return preview.clone();
        }
        let preview = if parsed.errors.is_empty() && is_previewable(&parsed.block, working_set) {
            if self.slot.is_busy() {
                // An interrupted evaluation still runs: show nothing for now
                // and evaluate this line on a later paint.
                return None;
            }
            self.evaluate(parsed, engine_state)
        } else {
            None
        };
        self.last = Some((Arc::clone(&parsed.block), preview.clone()));
        preview
    }

    /// Evaluates `parsed` on the thread of `slot` and waits `budget` for the
    /// value, then interrupts the evaluation and gives up on it.
    fn evaluate(
        &mut self,
        parsed: &ParsedHighlight,
        engine_state: &Arc<EngineState>,
    ) -> Option<String> {
        let (over, engine) = self
            .engine_state
            .get_or_insert_with(|| (engine_state.clone(), engine_state.clone()));
        // Another one, with the modules a line names, declares other commands.
        if !Arc::ptr_eq(over, engine_state) {
            (*over, *engine) = (engine_state.clone(), engine_state.clone());
        }
        // The evaluation before this one has ended, so the copy is this one's alone.
        let stop = Stop::default();
        host::stopped_by(Arc::make_mut(engine), &stop);
        let engine_state = Arc::clone(engine);

        let (sender, receiver) = mpsc::channel();
        let (block, delta) = (parsed.block.clone(), parsed.delta.clone());
        self.slot.submit(move || {
            // A const command that panics must not reach the REPL's panic
            // hook, which takes the terminal out of raw mode mid-edit. The
            // sender is dropped instead, and the paint gets no preview.
            let Ok(preview) =
                catch_completion_panic(|| evaluate_const_line(&engine_state, &block, &delta))
            else {
                return;
            };
            // The paint that asked may have stopped waiting.
            let _ = sender.send(preview);
        });
        receiver.recv_timeout(self.budget).unwrap_or_else(|_| {
            stop.stop();
            None
        })
    }
}

/// The value of `block` as the status line shows it, or `None` when it
/// isn't a constant, has nothing to show or was interrupted. The text is
/// [`shown_text`], cut
/// to [`PREVIEW_GRAPHEMES`], so a huge value costs a paint no more than one
/// that fills the row.
fn evaluate_const_line(
    engine_state: &EngineState,
    block: &Block,
    delta: &StateDelta,
) -> Option<String> {
    let mut working_set = StateWorkingSet::new(engine_state);
    working_set.delta = delta.clone();
    let span = block.span.unwrap_or_else(Span::unknown);
    let value = eval_const_subexpression(&working_set, block, PipelineData::empty(), span)
        .and_then(|data| data.into_value(span))
        .ok()?;
    // Interrupted while collected, a stream ends early: what it holds is
    // only part of the value, and nobody waits for it.
    if engine_state.signals().interrupted()
        || matches!(value, Value::Nothing { .. } | Value::Error { .. })
    {
        return None;
    }
    let mut text = shown_text(&value.to_expanded_string(", ", engine_state.get_config()));
    if let Some((end, _)) = text.grapheme_indices(true).nth(PREVIEW_GRAPHEMES) {
        text.truncate(end);
    }
    Some(text)
}

/// Whether every command in `block` is const, so it can be evaluated while
/// it is typed, and it computes something: a literal would preview as itself.
fn is_previewable(block: &Block, working_set: &StateWorkingSet) -> bool {
    #[derive(PartialEq)]
    enum Part {
        Computed,
        NotConst,
    }
    let mut parts = vec![];
    block.flat_map(
        working_set,
        &|expr| match &expr.expr {
            Expr::Call(call) if working_set.get_decl(call.decl_id).is_const() => {
                vec![Part::Computed]
            }
            Expr::Call(_)
            | Expr::ExternalCall(..)
            | Expr::Closure(_)
            | Expr::RowCondition(_)
            | Expr::Collect(..)
            | Expr::Overlay(_) => vec![Part::NotConst],
            Expr::BinaryOp(..) | Expr::UnaryNot(_) | Expr::Var(_) => vec![Part::Computed],
            Expr::FullCellPath(path) if !path.tail.is_empty() => vec![Part::Computed],
            _ => vec![],
        },
        &mut parts,
    );
    let redirected = block
        .pipelines
        .iter()
        .flat_map(|pipeline| &pipeline.elements)
        .any(|element| element.redirection.is_some());
    !redirected && parts.contains(&Part::Computed) && !parts.contains(&Part::NotConst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{
        ShellError, Signals,
        engine::{Command, PromptContents},
        record,
    };
    use nu_utils::time::Instant;
    use std::{
        sync::{OnceLock, atomic::AtomicBool},
        thread,
    };

    fn base_engine() -> EngineState {
        static BASE: OnceLock<EngineState> = OnceLock::new();
        let base = BASE.get_or_init(|| {
            let mut engine =
                nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
            for name in ["PATH", "PWD"] {
                let value = std::env::var(name).unwrap_or_default();
                engine.add_env_var(name.into(), Value::test_string(value));
            }
            engine
        });
        let mut engine = base.clone();
        engine.prompt_state = Arc::default();
        engine
    }

    /// The status line of an engine that has run `source`.
    fn status_line_in(
        mut engine: EngineState,
        source: &str,
        config: StatusLineConfig,
    ) -> NuStatusLine {
        let mut working_set = StateWorkingSet::new(&engine);
        nu_parser::parse(&mut working_set, None, source.as_bytes(), false);
        let errors = &working_set.parse_errors;
        assert!(errors.is_empty(), "{errors:?}");
        let delta = working_set.render();
        engine.merge_delta(delta).expect("merge");
        let styles = StatusStyles::new(
            Style::new().fg(Color::DarkGray),
            Style::new().fg(Color::Red),
        );
        let stack = Arc::new(Stack::new());
        let cache = LineParseCache::default();
        let mut status_line = NuStatusLine::new(Arc::new(engine), stack, cache, config, styles);
        status_line.preview.budget = Duration::from_secs(60);
        status_line
    }

    fn status_line(config: StatusLineConfig) -> NuStatusLine {
        status_line_in(base_engine(), "", config)
    }

    /// Everything but the preview, which reads what the machine running the test holds.
    fn no_preview() -> StatusLineConfig {
        StatusLineConfig {
            preview: false,
            ..StatusLineConfig::default()
        }
    }

    fn only(part: &str) -> StatusLineConfig {
        StatusLineConfig {
            errors: part == "errors",
            signature: part == "signature",
            output_type: part == "type",
            preview: part == "preview",
            ..StatusLineConfig::default()
        }
    }

    fn draw(status_line: &mut NuStatusLine, line: &str, pos: usize, columns: u16) -> String {
        reedline::StatusLine::status(status_line, line, pos, columns, false)
    }

    /// What is said of `line` with the cursor at `pos`, wherever it is drawn.
    fn said_at(status_line: &mut NuStatusLine, line: &str, pos: usize) -> String {
        let drawn = draw(status_line, line, pos, 1000);
        drawn.trim_start().to_owned()
    }

    fn said(status_line: &mut NuStatusLine, line: &str) -> String {
        said_at(status_line, line, line.len())
    }

    /// Checks what is said of each line, in which `‸` stands for the cursor when it is not at
    /// the end.
    #[track_caller]
    fn check(status_line: &mut NuStatusLine, cases: &[(&str, &str)]) {
        for (marked, want) in cases {
            let pos = marked.find('‸').unwrap_or(marked.len());
            let line = marked.replace('‸', "");
            status_line.preview.slot.wait_idle(Duration::from_secs(10));
            assert_eq!(said_at(status_line, &line, pos), *want, "{marked:?}");
        }
    }

    fn spawn_with_stack(megabytes: usize, f: impl FnOnce() + Send + 'static) {
        let thread = thread::Builder::new().stack_size(megabytes * 1024 * 1024);
        thread.spawn(f).unwrap().join().unwrap()
    }

    #[test]
    fn signature_of_what_comes_next() {
        #[rustfmt::skip]
        let cases = [
            ("str substring ", "<range> ...(rest)   The range of indexes to take"),
            // A name being typed is the menu's, and what an external takes is not known.
            ("sort-by", ""), ("cargo build", ""), ("ls | each {|f| $f.name | cargo", ""),
            ("let x = ", ""), ("ls --al", ""), ("ls --all", ""), ("ls | length ", ""),
            ("ls | select name type ", ""),
            // A condition that has begun.
            ("ls | where nope ", ""), ("ls | where type == ", ""), ("ls | where size > 1kb and ", ""),
            // What is handed on.
            ("[[a b]; [1 2]] | ", "table<a, b>"), ("{a: 1, b: 2} | ", "record<a, b>"),
            ("[1 2] | ", "list<int>"), ("ls | where size > 0b | ", "table<name, type, size, modified>"),
            ("[[a b]; [1 2]] | each { ", "$in: record<a, b>"),
            ("[[a b]; [1 2]] | each { $in.a }", ""),
        ];
        let mut status_line = status_line(only("signature"));
        check(&mut status_line, &cases);
        for (line, start) in [
            ("str replace ", "<find: string> <replace>"),
            ("str replace a ", "<replace: string | closure>"),
            ("ls | first ", "(rows: int | filesize)"),
            ("ls | select ", "...(rest: cell-path)"),
            ("sort-by ", "...(comparator:"),
            ("into datetime --format ", "string   Specify"),
            ("ls | where ", "<condition>"),
        ] {
            let said = said(&mut status_line, line);
            assert!(said.starts_with(start), "{line}: {said}");
        }
        assert_eq!(
            draw(&mut status_line, "str replace ", 12, 20).trim_start(),
            "<find: string> …"
        );
    }

    /// One place decides what is said: a fault takes the row, whatever else could be shown.
    #[test]
    fn faults_are_shown_unless_still_being_typed() {
        #[rustfmt::skip]
        let cases = [
            ("ls --hepl ", "✗ `ls` has no flag `--hepl`: `--help`?"),
            ("ls --hepl", ""),
            ("if true {1} els {2} ", "✗ `els` is no keyword of `if`: `else`?"),
            ("try {1} cacth {2} ", "✗ `cacth` is no keyword of `try`: `catch`?"),
            ("ls --he‸pl x", "✗ `ls` has no flag `--hepl`: `--help`?"),
            ("ls --hepl | str downca‸se --nope x", "✗ `ls` has no flag `--hepl`: `--help`?"),
            (r#"let x: int = "a" "#, "✗ Type mismatch: expected int, found string"),
            (r#"let x: int = "a""#, ""),
            ("str substring ", ""), ("if true {", ""), ("use ./consts.nu *; $X + 1", ""),
            ("str substring | str length", "✗ Missing required positional argument: missing range"),
            ("[1 2] | str downcase | ls", "✗ Command does not support list<int> input"),
            ("hide $env.bar ", "✗ Not a constant: Value is not a parse-time constant"),
            ("const y = 1.. | last 2 ", "✗ Incorrect value: Range must be bounded"),
            ("const c = ('a-b' | split column '-' col col) ",
                "✗ Record field or table column used twice: col: field redefined here"),
            ("$X + 1", "✗ Variable not found"),
            // A command whose name goes on takes what its first word alone does not.
            ("'a' | into in", ""), ("'a' | str ", ""),
            ("'a' | math smu x", "✗ `smu` is no subcommand of `math`: `sum`?"),
            ("'a' | math zzz x", "✗ `zzz` is no subcommand of `math`"),
            // What auto-pairs put after the cursor doesn't finish the text before it.
            ("let x: int = (‸)", ""), ("(1 + ‸)", ""),
            ("(ls --hepl ‸)", "✗ `ls` has no flag `--hepl`: `--help`?"),
        ];
        check(&mut status_line(only("errors")), &cases);
        let mut all = status_line(no_preview());
        for (line, want) in cases {
            if !want.is_empty() {
                check(&mut all, &[(line, want)]);
            }
        }
    }

    #[test]
    fn faults_of_conditions() {
        let source = "const files = [[size name]; [1kb a]]
            const other = {foo: 1}
            alias big = any size > 1kb";
        let mut status_line = status_line_in(base_engine(), source, only("errors"));
        #[rustfmt::skip]
        let cases = [
            ("$files | where name = a ", "✗ `=` is written `==`"),
            ("$files | where name == a && size > 1kb ", "✗ `&&` is written `and`"),
            ("$files | where nope == 1 ", "✗ the rows have no column `nope`"),
            ("$files | where size > 1kb and not nope ", "✗ the rows have no column `nope`"),
            ("$files | where no‸pe ", "✗ the rows have no column `nope`"),
            ("$files | where nope", ""), ("$files | where nope -h", ""),
            ("[[a]; [{b: 1}]] | where a.c == 1 ", "✗ the rows have no column `a.c`"),
            ("[[a]; [{b: 1}]] | where a.b == 1 ", ""),
            // Not known to be missing, or not of the row.
            ("$files | where nope? == 1 ", ""),
            ("$files | where $other.foo == 1 ", ""),
            ("$files | where $it.name == a ", ""),
            // The condition of an alias is not on the line.
            ("$files | big ", ""),
        ];
        check(&mut status_line, &cases);
        // The first is said, where there are more.
        for line in [
            "$files | where size > 'big' ",
            "$files | where size > 'big' and nope == 1 ",
        ] {
            let said = said(&mut status_line, line);
            assert!(
                said.starts_with("✗") && !said.contains("nope"),
                "{line}: {said}"
            );
        }
    }

    #[test]
    fn programs_that_are_not_there() {
        let source = "alias mine = no-such-program-here --flag";
        let mut status_line = status_line_in(base_engine(), source, only("errors"));
        #[rustfmt::skip]
        let cases = [
            ("no-such-program-here ", "✗ `no-such-program-here` is no command"),
            ("lenght ", "✗ `lenght` is no command: `length`?"), // spellchecker:disable-line
            ("no-such-program-here", ""),
            ("ls; no-such-program-here x", "✗ `no-such-program-here` is no command"),
            // A path is one's own to write.
            ("./no-such-program-here ", ""), (".. ", ""),
            // An alias runs what its definition names.
            ("mine ", "✗ `no-such-program-here` is no command"),
        ];
        check(&mut status_line, &cases);
    }

    #[test]
    fn output_types() {
        let ls = "→ table<name: string, type: string, size: filesize, modified: datetime>";
        #[rustfmt::skip]
        let cases = [
            ("[1 2 3] | math sum ", "→ number"), ("[1 2 3] | math sum", ""),
            ("[1 2 3]; ", ""), ("[1 2 3] # a;b", "→ list<int>"),
            ("ls | ", ls), ("ls | get name", "→ list<string>"),
            ("ls | update name {|r| [1 2] | math sum }", &ls.replacen("string", "any", 1)),
            ("ls | update name {|r| [1 2] | math sum ‸ }", "→ number"),
            ("ls | update name {|r| [1 2] | math sum ", "→ number"),
            ("ls | update name {|r| [1 2] | math sum", ""),
            ("ls | update name {|r| [1 2] | ‸}", "→ list<int>"),
            ("([1 2] | math sum ‸| into string)", "→ number"),
            ("let x = [1 2] | math sum ", "→ number"), ("let rows = ls; $rows | ", ls),
        ];
        check(&mut status_line(only("type")), &cases);
    }

    #[test]
    fn previews_of_const_lines() {
        #[rustfmt::skip]
        let cases = [
            (r#""a,b" | split row ",""#, "= [a, b]"), ("1 + 2", "= 3"),
            (r#""a\t\u{85}b" | str trim"#, r"= a\t\u{85}b"),
            (r#""\e]8;;http://a\u{7}" + "link""#, "= link"),
            (r#""a\u{7}b" | str trim"#, "= ab"),
            (r#"(ansi red) + "hot""#, "= hot"),
            ("[1 2 3]; describe", "= nothing"), (r#""abc""#, ""), ("ls | length", ""),
        ];
        check(&mut status_line(only("preview")), &cases);
        check(&mut status_line(only("none")), &[("1 + 2", "")]);
    }

    /// A line is evaluated once as the cursor moves on it, and again when it is typed again:
    /// what it reads may have changed.
    #[test]
    fn preview_follows_the_parse() {
        let dir = tempfile::TempDir::new().expect("temp dir created");
        let probe = dir.path().join("probe");
        let line = "'probe' | path exists";
        for between in ["", "1 + 2"] {
            let _ = std::fs::remove_file(&probe);
            let mut engine = base_engine();
            let pwd = Value::test_string(dir.path().to_string_lossy());
            engine.add_env_var("PWD".into(), pwd);
            let mut status_line = status_line_in(engine, "", only("preview"));
            check(&mut status_line, &[(line, "= false")]);
            std::fs::write(&probe, b"").expect("probe file created");
            for pos in [0, 8] {
                assert_eq!(said_at(&mut status_line, line, pos), "= false");
            }
            for typed in [between, "2 + 2", "3 + 3"] {
                let _ = said(&mut status_line, typed);
            }
            check(&mut status_line, &[(line, "= true")]);
        }
    }

    /// A previewed command that panics, or takes too long, costs its preview and nothing else.
    #[test]
    fn previews_that_fail() {
        #[derive(Clone)]
        struct Panics;
        impl Command for Panics {
            fn name(&self) -> &str {
                "panics"
            }
            fn description(&self) -> &str {
                "panics"
            }
            fn is_const(&self) -> bool {
                true
            }
            fn signature(&self) -> Signature {
                Signature::build("panics").input_output_type(Type::Nothing, Type::Int)
            }
            fn run(
                &self,
                _: &EngineState,
                _: &mut Stack,
                _: &nu_protocol::engine::Call,
                _: PipelineData,
            ) -> Result<PipelineData, ShellError> {
                panic!("bug")
            }
            fn run_const(
                &self,
                _: &StateWorkingSet,
                _: &mut Stack,
                _: &nu_protocol::engine::Call,
                _: PipelineData,
            ) -> Result<PipelineData, ShellError> {
                panic!("bug")
            }
        }
        let mut engine = base_engine();
        let mut working_set = StateWorkingSet::new(&engine);
        working_set.add_decl(Box::new(Panics));
        let delta = working_set.render();
        engine.merge_delta(delta).expect("merge");
        let mut panicking = status_line_in(engine, "", only("preview"));
        check(&mut panicking, &[("panics", ""), ("1 + 2", "= 3")]);

        let mut slow = status_line(only("preview"));
        slow.preview.budget = Duration::ZERO;
        assert_eq!(said(&mut slow, "1..1000000 | math sum"), "");
        slow.preview.slot.wait_idle(Duration::from_secs(10));

        // An evaluation that was given up on may still run: the paint doesn't wait for it.
        let mut busy = status_line(only("preview"));
        let (release, held) = mpsc::channel::<()>();
        busy.preview.slot.submit(move || {
            let _ = held.recv();
        });
        assert_eq!(said(&mut busy, "1 + 2"), "");
        drop(release);
        check(&mut busy, &[("1 + 2", "= 3")]);
    }

    /// Interrupted before it starts, so that nothing depends on how fast it would be.
    #[test]
    fn const_evaluation_is_interrupted() {
        let mut engine = base_engine();
        engine.set_signals(Signals::new(Arc::new(AtomicBool::new(true))));
        let cache = LineParseCache::default();
        let parsed = cache.parsed(&engine, "1..100000000000 | math abs");
        assert_eq!(
            evaluate_const_line(&engine, &parsed.block, &parsed.delta),
            None
        );
        // A constant is evaluated as it is parsed, and that is interrupted as well.
        let parsed = cache.parsed(&engine, "const xs = 1..100000000000 | math abs");
        let mut errors = parsed.errors.iter().map(ToString::to_string);
        assert!(errors.any(|error| error.contains("interrupted")));
    }

    #[test]
    fn long_and_deep_lines() {
        let long = draw(
            &mut status_line(only("preview")),
            "1..20000 | math abs",
            19,
            u16::MAX,
        );
        assert!(long.ends_with('…') && long.width() == usize::from(u16::MAX));

        spawn_with_stack(8, || {
            let nested = format!("{}1 + 1{}", "(".repeat(64), ")".repeat(64));
            assert_eq!(said(&mut status_line(only("preview")), &nested), "= 2");
        });

        let started = Instant::now();
        spawn_with_stack(32, || {
            let (open, close) = ("ls | each {|x| (".repeat(40), ") }".repeat(40));
            let deep = format!("{open}ls | length{close}");
            let mut status_line = status_line(StatusLineConfig::default());
            for pos in 0..=deep.len() {
                let _ = said_at(&mut status_line, &deep, pos);
            }
        });
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn extern_signatures() {
        let source = r#"
            type target-session = string
            type ssh-target = [ (user: string "@")? host: string ]
            # Annotate file lines with commit information
            extern "git annotate" [-b, (revision: string)? # The revision to annotate at
                file: path # The file to annotate
            ]
            # Attach to a session
            extern "tmux attach-session(attach a)" [-c: directory, -E, -t: target-session # Session to attach to
            ]
            extern ssh [destination: ssh-target # Remote destination
            ]
            extern mycp [source: path # Source file
                dest: path]
            extern mycp [-t: directory, ...sources: path]
            extern single [item: string]
            type rev = [rev: string (("~" | "^") (int)?)*]
            extern co [target: rev # The revision
            ]
            extern "tool build" []
            extern tool [command: string, ...args: string]
            # Take one or two
            extern pair [one: string]
            extern pair [one: string two: string]
            # Run a command; end with `;` or `+`
            extern runner [-exec: string@(command --until [";" "+"])]
            # Print help or the version
            extern arch [(--help | --version)]
            # Create or extract archives
            extern arch [(-c | -x), -f: path]
            # Pick a mode. The rest is said elsewhere.
            extern pick [mode: string@[one two three four], ...rest: string]
            extern verb [a: string, "then", ...chain: string]
            extern verb [a: string, "+", ...plus: string]
        "#;
        #[rustfmt::skip]
        let cases = [
            ("git annotate ", "(revision: string) <file>   The revision to annotate at"),
            ("git annotate HEAD~1 ", "<file: path>   The file to annotate"),
            ("git annotate", ""), ("tmux attach-session", ""),
            ("tmux attach-session ", "[options]   Attach to a session"),
            ("tmux attach-session -t ", "-t <target-session>   Session to attach to"),
            ("tmux attach -t ", "-t <target-session>   Session to attach to"),
            ("ssh ", "<destination: ssh-target>   Remote destination"),
            ("ssh bob@", "destination: [<user>@]<host>   Remote destination"),
            ("mycp ", "<source: path> <dest> │ +1 more   Source file"),
            ("git annotate HEAD file ", "[options]   Annotate file lines with commit information"),
            ("git annotate HEAD file extra ", ""),
            ("pair ", "<one: string> <two>   Take one or two"), ("tool b", ""),
            ("co ma", "target: <rev>[(~|^)[<int>]]…   The revision"), ("git ", "<subcommand>"),
            ("runner -exec ", "-exec: <command>   Run a command; end with `;` or `+`"),
            ("runner -exec rm ", "-exec ...(arguments)   Run a command; end with `;` or `+`"),
            ("arch ", "[options]"), ("arch -c ", "[options]   Create or extract archives"),
            ("pick ", "<mode> ...(rest)   Pick a mode"), ("verb ", "<a: string> …"),
        ];
        check(
            &mut status_line_in(base_engine(), source, only("signature")),
            &cases,
        );
        #[rustfmt::skip]
        let faults = [
            // spellchecker:off
            ("arch --versoin ", "✗ `--versoin` is no option of `arch`: `--version`?"),
            ("arch --versoin", ""), ("arch --versoin x", "✗ `--versoin` is no option of `arch`: `--version`?"),
            ("git anotate HEAD ", "✗ `anotate` is no subcommand of `git`: `annotate`?"),
            // spellchecker:on
            // What isn't declared may be there all the same.
            ("git annotate HEAD file extra ", ""), ("git annotate --other ", ""), ("git frob x ", ""),
        ];
        check(
            &mut status_line_in(base_engine(), source, only("errors")),
            &faults,
        );

        // The wrappers nu_scripts declares, which hand the rest of the line to their command.
        let wrappers = include_str!("../../../tests/fixtures/wrappers.nu");
        let source = format!("{source}\n{wrappers}");
        #[rustfmt::skip]
        let wrapped = [
            ("sudo git annotate HEAD~1 ", "<file: path>   The file to annotate"),
            ("sudo FOO=1 git annotate HEAD~1 ", "<file: path>   The file to annotate"),
            ("env FOO=1 tmux attach-session -t ", "-t <target-session>   Session to attach to"),
            ("sudo git", ""), ("sudo git annotate", ""), ("sudo git ", "<subcommand>"),
        ];
        check(
            &mut status_line_in(base_engine(), &source, only("signature")),
            &wrapped,
        );
    }

    /// The status line says what the menu does not: where an option stands among the positionals
    /// still to come, which part of a word may come next, marked `«…»` here, and, past a few
    /// choices, only the slot they are for.
    #[test]
    fn extern_status_says_where_the_cursor_stands() {
        let source = r#"
            type rev = [rev: string]
            type revs = [(rev)? ((".." | "...") (rev)?)?]
            extern log [revs?: revs, ...paths: path, --oneline]
            type test = ((-a | -b | -c | -d | -e))
            extern search [...start: path, ...expr: test]
        "#;
        let mut status_line = status_line_in(base_engine(), source, only("signature"));
        let bold = Style::new().bold();
        status_line.styles = StatusStyles::new(Style::new(), Style::new());
        (status_line.styles.active, status_line.styles.types) = (bold, bold);
        for (line, want) in [
            ("log -", "«[options]» (revs) ...(paths)"),
            ("log ma", "revs: [«<rev>»][(..|...)[<rev>]] ...(paths)"),
            ("log main..", "revs: [<rev>][(..|...)[«<rev>»]] ...(paths)"),
            ("search . -", "«<expr: test>»"),
            ("search ", "«<start: path>»"),
        ] {
            let drawn =
                reedline::StatusLine::status(&mut status_line, line, line.len(), 1000, true);
            let marked = drawn
                .replace(&bold.prefix().to_string(), "«")
                .replace(&bold.suffix().to_string(), "»")
                .replace("»«", "");
            assert_eq!(marked.trim_start(), want, "{line}");
        }
    }

    #[test]
    fn drawn_under_the_text_it_is_about() {
        let mut status_line = status_line(no_preview());
        let prompt = |left: &str, indicator: &str| PromptContents {
            left: Some(left.into()),
            indicator: Some(indicator.into()),
            multiline: Some("::: ".into()),
            ..Default::default()
        };
        let state = status_line.engine_state.prompt_state.clone();
        state.set_contents(prompt("\x1b[32m~/work\x1b[0m\n", "❯ "));
        for (line, pos, under) in [
            ("ls | each { ls }", 5, "| "),
            ("ls | each { ls }", 12, "ls }"),
            ("ls|", 3, "|"),
            ("ls | first 3", 12, "3"),
            ("ls | each { try { ls | cargo clean } }", 23, "| cargo"),
            ("ls --hepl | first ", 18, "--hepl"),
        ] {
            let drawn = draw(&mut status_line, line, pos, 200);
            let column = drawn.len() - drawn.trim_start().len();
            let under_column = 2 + line.find(under).expect(under);
            // A `|` followed by a space is what the cursor has left behind.
            let after = if under == "| " || under == "| cargo" {
                2
            } else {
                0
            };
            assert_eq!(column, under_column + after, "{line}: {drawn}");
        }
        let column = |drawn: String| drawn.len() - drawn.trim_start().len();
        assert_eq!(
            column(draw(&mut status_line, "ls |\n  first ", 13, 120)),
            4 + 8
        );
        state.set_contents(prompt("~/long/path", "\n>> "));
        assert_eq!(column(draw(&mut status_line, "ls | ", 5, 120)), 3 + 5);
    }

    #[test]
    fn rendered_in_one_row() {
        #[rustfmt::skip]
        let cases = [
            ("abcdefghij", 0, 20, "  abcdefghij"), ("abcdefghij", 0, 12, "  abcdefghij"),
            ("abcdefghij", 0, 10, "  abcdefg…"), ("abcd", 6, 20, "      abcd"),
            ("abcd", 18, 20, "                abcd"),
            ("\x1b[31mhot\x1b[0m", 0, 20, "  hot"), ("\x1b[31mhot\x1b[0m", 0, 4, "  h…"),
            ("\x1b[31mhot\x1b[0m", 0, 5, "  hot"),
            ("a\u{7f}\u{85}\tb\r\n", 0, 22, r"  a\u{7f}\u{85}\tb\r\n"),
            ("a\u{7f}\u{85}\tb\r\n", 0, 21, r"  a\u{7f}\u{85}\tb\r…"),
            ("\u{644}\u{627}\u{644}\u{627}", 0, 5, "  \u{644}\u{627}…"),
        ];
        for (text, lead, columns, want) in cases {
            let segments = [(Style::new(), text.to_owned())];
            assert_eq!(render(&segments, lead, columns, false), want);
        }
        let style = Style::new().fg(Color::DarkGray);
        let hot = render(&[(style, "\x1b[31mhot\x1b[0m".into())], 0, 20, true);
        assert_eq!(hot, format!("  {}", style.paint("hot")));
    }

    #[test]
    fn styles_from_the_config() {
        let styles = |entries: Vec<(&str, Value)>| {
            let mut engine_state = EngineState::new();
            let color_config = entries.into_iter().map(|(k, v)| (k.into(), v)).collect();
            engine_state.set_config(Config {
                color_config,
                ..Config::default()
            });
            let stack = Stack::new();
            let computer = StyleComputer::from_config(&engine_state, &stack);
            let styles = StatusStyles::from_config(engine_state.get_config(), &computer);
            (styles.text, styles.active, styles.error, styles.types)
        };
        let error = record! {
            "fg" => Value::test_string("yellow"),
            "attr" => Value::test_string("b"),
        };
        let (cyan, blue) = (Style::new().fg(Color::Cyan), StatusStyles::default_text());
        assert_eq!(
            styles(vec![
                ("status_line", Value::test_string("cyan")),
                ("status_line_error", Value::test_record(error)),
                ("shape_type", Value::test_string("purple")),
            ]),
            (
                cyan,
                cyan.bold().underline(),
                Style::new().fg(Color::Yellow).bold(),
                cyan.bold().underline().fg(Color::Purple),
            ),
        );
        let active = blue.bold().underline();
        assert_eq!(
            styles(vec![("hints", Value::test_string("dark_gray"))]),
            (
                blue,
                active,
                Style::new().fg(Color::Red),
                active.fg(Color::LightGreen)
            ),
        );
    }

    /// Any byte offset is a place to ask about, whatever the characters.
    #[test]
    fn multibyte_lines() {
        let source = "extern デモ [名前: string, --モード(-m): string]";
        let mut status_line = status_line_in(base_engine(), source, no_preview());
        check(&mut status_line, &[("デモ ", "<名前: string>")]);
        let line = "デモ 🦀 --モード ";
        for pos in 0..=line.len() + 1 {
            let _ = draw(&mut status_line, line, pos, 80);
        }
    }

    #[test]
    fn auto_pairs_leave_the_slot_as_typed() {
        let mut status_line = status_line(no_preview());
        for (before, after, start) in [
            (r#"str replace ""#, r#"""#, "<find: string>"),
            (r#"str replace "foo"#, r#"""#, "<find: string>"),
        ] {
            let said = said_at(&mut status_line, &format!("{before}{after}"), before.len());
            assert!(said.starts_with(start), "{before}: {said}");
        }
    }

    #[test]
    fn visual_columns() {
        for (margin, row, width, want) in [
            // A tab goes on to the next stop, 8 columns apart.
            ("> ", "a\t", 80, 8),
            ("\x1b[32m❯ \x1b[0m", "ab\tc", 80, 9),
            ("~/work\n> ", "ab", 80, 4),
            // A control byte is drawn as `^A`.
            ("> ", "a\x01b", 80, 6),
            // A wide character that doesn't fit goes on to the next row.
            ("", "abcdefghiあ", 10, 2),
            ("", "abcdefghあ", 10, 0),
        ] {
            assert_eq!(
                visual_column(margin, row, width),
                want,
                "{margin:?} {row:?}"
            );
        }
    }
}
