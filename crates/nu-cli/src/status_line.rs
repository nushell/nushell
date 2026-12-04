//! The REPL's status line: a row under the line being edited that says what the line does not
//! already say, drawn under the text it is about. It starts at the parameter the cursor is at and
//! holds what is still to come, as what is written and the command's name are right above it.
//! In a row condition it is how many rows pass, and after a `|` what is handed on. What is wrong
//! with the line is drawn on the words at fault, with the words for it here while the cursor is
//! on them. A line of const commands shows its value.

use crate::{
    completions::{
        catch_completion_panic, condition,
        declared::{HighlightCatalog, describe_atoms},
        evaluate_text, failure_of,
        host::BgQueue,
        rank::damerau_levenshtein,
    },
    signature_help::{SignatureLabel, find_active_call, in_closure_params},
    syntax_highlight::{LineParseCache, ParsedHighlight, external_is_resolved},
    validation::is_incomplete,
};
use nu_ansi_term::{Color, Style};
use nu_color_config::StyleComputer;
use nu_completion::{ActiveSlot, Atom, CallHelp, Catalog, SlotSummary, call_view};
use nu_parser::{
    FlatShape, TokenContents,
    cursor::{self, Wants, find_flag, pending_flag_value},
    lex, math_result_type,
};
use nu_protocol::{
    Config, FlagSpec, FlagValue, Hole, ParseError, PipelineData, Signals, Span, StatusLineConfig,
    SyntaxShape, Type, Value,
    ast::{Argument, Block, Call, Expr, Expression, Operator, PipelineElement, Traverse, path_at},
    engine::{EngineState, Stack, StateDelta, StateWorkingSet},
    eval_const::eval_const_subexpression,
};
use nu_utils::strip_ansi_unlikely;
use reedline::{Prompt, RepaintSignal};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// How long a paint waits for a const preview before interrupting it.
const PREVIEW_BUDGET: Duration = Duration::from_millis(25);

/// The stack of the preview thread, as roomy as nu-dap's evaluation thread.
/// Const evaluation recurses for each level of nesting, and a line nested
/// deep enough to overflow the default 2 MiB would abort the REPL.
const PREVIEW_STACK_SIZE: usize = crate::completions::EVALUATION_STACK_SIZE;

/// The most graphemes of a preview kept: more than a row of `u16::MAX`
/// columns, the widest a terminal reports, so `render` still decides where
/// the ellipsis goes.
const PREVIEW_GRAPHEMES: usize = u16::MAX as usize;

/// Between the signature, the type and the preview.
const GAP: &str = "   ";

/// Ahead of the status, to set it apart from output.
const INDENT: &str = "  ";

/// Styled text, drawn one after another.
type Segments = Vec<(Style, String)>;

/// The [`reedline::StatusLine`] of the REPL, built for each prompt.
pub(crate) struct NuStatusLine {
    engine_state: Arc<EngineState>,
    /// The stack the line is read with, so that a pipeline the status runs sees the same `$env`
    /// and working directory the command will.
    stack: Arc<Stack>,
    parse_cache: LineParseCache,
    config: StatusLineConfig,
    styles: StatusStyles,
    preview: ConstPreview,
    rows: OffThePaint<Type>,
    trials: OffThePaint<String>,
    /// How many rows a pipeline gives, for what a condition lets through.
    counts: OffThePaint<usize>,
    /// What the last condition to run let through, for the pipeline before it: `(input, passed,
    /// of)`. It stays, dimmed, while the condition is being written and does not run.
    passed: Mutex<Option<(String, usize, usize)>>,
    programs: Programs,
    /// Whether the sign's note shows on this paint, which takes the room of what the parameter
    /// being typed is for.
    noted: bool,
    /// The width of the screen the status was last asked for.
    columns: u16,
}

/// What is worked out of pipelines by running them, kept by their text: the types of the rows
/// one gives, which say what a condition's columns hold when the commands before it do not
/// declare it (as `ls` does not), or why one fails. Each pipeline runs once, off the paint, on a
/// single persistent worker queue. A paint before it is done shows nothing of it, and the paint
/// asked for once it is shows it.
struct OffThePaint<T> {
    known: Arc<Mutex<std::collections::HashMap<String, Option<T>>>>,
    queue: BgQueue,
    /// Asks for the paint that shows what was worked out.
    repaint: Option<RepaintSignal>,
}

impl<T> Default for OffThePaint<T> {
    fn default() -> Self {
        Self {
            known: Arc::default(),
            queue: BgQueue::new("status line run"),
            repaint: None,
        }
    }
}

impl<T: Clone + Send + 'static> OffThePaint<T> {
    /// What `work` made of `text`, if it is done; otherwise it starts it.
    fn get(
        &self,
        engine_state: &Arc<EngineState>,
        stack: &Arc<Stack>,
        text: &str,
        work: fn(&EngineState, &Stack, &str) -> Option<T>,
    ) -> Option<T> {
        let mut known = self.known.lock().ok()?;
        if let Some(found) = known.get(text) {
            return found.clone();
        }
        // Marked as being worked out, so that a paint while it is does not start it again.
        known.insert(text.to_owned(), None);
        drop(known);
        let (engine_state, stack, text, known, repaint) = (
            Arc::clone(engine_state),
            Arc::clone(stack),
            text.to_owned(),
            Arc::clone(&self.known),
            self.repaint.clone(),
        );
        self.queue.push(move || {
            let made = catch_completion_panic(|| work(&engine_state, &stack, &text))
                .ok()
                .flatten();
            let shows = made.is_some();
            if let Ok(mut known) = known.lock() {
                known.insert(text, made);
            }
            if let Some(repaint) = repaint.filter(|_| shows) {
                repaint.request_repaint();
            }
        });
        None
    }
}

/// The type of the rows the pipeline `text` gives.
fn rows_of(engine_state: &EngineState, stack: &Stack, text: &str) -> Option<Type> {
    evaluate_text(engine_state, stack, text).map(|value| value.get_type())
}

/// How many rows the pipeline `text` gives.
fn count_of(engine_state: &EngineState, stack: &Stack, text: &str) -> Option<usize> {
    let value = evaluate_text(engine_state, stack, text)?;
    Some(match value.as_ref() {
        Value::List { vals, .. } => vals.len(),
        _ => 1,
    })
}

/// Why the pipeline `text` fails.
fn failure(engine_state: &EngineState, stack: &Stack, text: &str) -> Option<String> {
    failure_of(engine_state, stack, text)
}

/// How the parts of the status line are drawn.
pub(crate) struct StatusStyles {
    /// Everything but what the styles below pick out.
    pub(crate) text: Style,
    /// The parameter the cursor is on.
    pub(crate) active: Style,
    /// An error, which takes the whole row.
    pub(crate) error: Style,
    /// The type of the parameter the cursor is on, in the colour the line gives a signature.
    pub(crate) types: Style,
}

impl StatusStyles {
    /// The status line drawn in `text`, with the parameter the cursor is on
    /// in bold and underlined, and errors in `error`.
    pub(crate) fn new(text: Style, error: Style) -> Self {
        Self {
            text,
            active: text.bold().underline(),
            error,
            types: text.bold().underline(),
        }
    }

    /// These styles, with types in the colour of `types`.
    pub(crate) fn with_types(self, types: Style) -> Self {
        let types = match types.foreground {
            Some(color) => self.active.fg(color),
            None => self.active,
        };
        Self { types, ..self }
    }

    /// The colour of types where `color_config.status_line_type` sets none: a muted sage, apart
    /// from the colours a prompt and the line's highlighting use.
    pub(crate) fn default_types() -> Style {
        Style::new().fg(Color::Fixed(108))
    }

    /// The styles `color_config` sets: `status_line`, or [`StatusStyles::default_text`] when it
    /// doesn't, and `status_line_error`, red unless set.
    pub(crate) fn from_config(config: &Config, style_computer: &StyleComputer) -> Self {
        // Like `hints` closures, these only get `null` passed in.
        let nothing = Value::nothing(Span::unknown());
        let text = if config.color_config.contains_key("status_line") {
            style_computer.compute("status_line", &nothing)
        } else {
            Self::default_text()
        };
        Self::new(text, style_computer.compute("status_line_error", &nothing)).with_types(
            if config.color_config.contains_key("status_line_type") {
                style_computer.compute("status_line_type", &nothing)
            } else {
                Self::default_types()
            },
        )
    }

    /// The style of the status line unless `color_config.status_line` is set: a muted steel blue
    /// of its own, apart from the dark gray of the history hints that would otherwise be taken
    /// for the same thing.
    pub(crate) fn default_text() -> Style {
        Style::new().fg(Color::Fixed(67))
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
            engine_state,
            stack,
            parse_cache,
            config,
            styles,
            preview: ConstPreview::default(),
            rows: OffThePaint::default(),
            trials: OffThePaint::default(),
            counts: OffThePaint::default(),
            passed: Mutex::default(),
            programs: Programs::default(),
            noted: false,
            columns: u16::MAX,
        }
    }

    /// Asks for a paint through `repaint` once what a pipeline was run for is known.
    pub(crate) fn with_repaint(mut self, repaint: RepaintSignal) -> Self {
        self.rows.repaint = Some(repaint.clone());
        self.counts.repaint = Some(repaint.clone());
        self.trials.repaint = Some(repaint);
        self
    }

    /// The parts of the status for `line` with the cursor at byte `pos`, and the byte of `line`
    /// it is about, which it is drawn under: the word being typed, or the pipeline element whose
    /// type it gives.
    fn segments(&mut self, line: &str, pos: usize) -> (Vec<(Style, String)>, usize) {
        // reedline keeps `pos` on a char boundary of `line`; a host that
        // doesn't gets no status rather than a panic.
        let Some(before_cursor) = line.get(..pos) else {
            return (vec![], 0);
        };
        if line.trim().is_empty() {
            return (vec![], 0);
        }
        // Under the token being typed: after the space or bracket before it, or on a `|` or `;`
        // just typed, which the status is then about.
        let boundary = (before_cursor.char_indices().rev())
            .find(|&(_, c)| c.is_whitespace() || "|;{([".contains(c));
        let mut anchor = match boundary {
            Some((at, '|' | ';')) if at + 1 == pos => at,
            Some((at, c)) => at + c.len_utf8(),
            None => 0,
        };
        let parsed = self.parse_cache.parsed(&self.engine_state, line);
        let offset = parsed.global_span_offset;
        let cursor = offset + pos;
        // Where the text typed before the cursor ends, so a cursor resting
        // after a space still belongs to the call or element before it.
        let typed = before_cursor.trim_end().len();
        // A `use` the parse didn't load leaves what it imports unknown, which
        // reads as errors the line doesn't have and changes what it computes.
        let imports_known = !parsed.skipped_module_load;

        let working_set = parsed.working_set(&self.engine_state);
        // What is wrong with the line is a sign at its end, and the sign's note, not this.

        let mut segments = vec![];
        // The last character typed before the cursor.
        if let Some(search) = typed.checked_sub(1).map(|i| offset + i) {
            if self.config.signature {
                segments.extend(self.signature(line, &parsed, &working_set, search, cursor));
            }
            // What the line gives, once there is nothing more to say about what is being written:
            // a vague type under every word is only more to read past.
            if self.config.output_type
                && segments.is_empty()
                && let Some((element, ty)) = output_type(&parsed.block, &working_set, search)
                && !matches!(ty, Type::List(inner) if matches!(**inner, Type::Any))
                && !matches!(ty, Type::OneOf(_))
            {
                segments.push((self.styles.text, format!("→ {ty}")));
                anchor = element.start.saturating_sub(offset);
            }
        }
        if self.config.preview
            && imports_known
            && let Some(value) =
                self.preview
                    .preview(line, &parsed, &working_set, &self.engine_state)
        {
            // The value is the whole line's.
            if segments.is_empty() {
                anchor = 0;
            }
            push_part(&mut segments, self.styles.text, format!("= {value}"));
        }
        (segments, anchor)
    }

    /// How far in from the edge of the screen the byte `anchor` of `line` is drawn: past the
    /// prompt on the first row of the buffer, past the multiline indicator on the others.
    fn column_of(&self, line: &str, anchor: usize) -> usize {
        let prompt = crate::NushellPrompt::shared(self.engine_state.prompt_state.clone());
        let row_start = line[..anchor].rfind('\n').map_or(0, |at| at + 1);
        let margin = if row_start == 0 {
            use reedline::{PromptEditMode, PromptHelixMode, PromptViMode};
            let mode = match self.engine_state.get_config().edit_mode {
                nu_protocol::EditBindings::Vi => PromptEditMode::Vi(PromptViMode::Insert),
                nu_protocol::EditBindings::Helix => PromptEditMode::Helix(PromptHelixMode::Insert),
                nu_protocol::EditBindings::Emacs => PromptEditMode::Emacs,
            };
            format!(
                "{}{}",
                prompt.render_prompt_left(),
                prompt.render_prompt_indicator(mode)
            )
        } else {
            prompt.render_prompt_multiline_indicator().into_owned()
        };
        // Only the prompt's last row is beside the buffer.
        let margin = margin.rsplit(['\n', '\r']).next().unwrap_or_default();
        let column = shown_text(margin).width() + shown_text(&line[row_start..anchor]).width();
        // A row longer than the screen goes on below, where its column starts over.
        column
            .checked_rem(usize::from(self.columns))
            .unwrap_or(column)
    }

    /// The signature of the call around `search`, with the parameter at
    /// `cursor` in the active style.
    fn signature(
        &self,
        line: &str,
        parsed: &ParsedHighlight,
        working_set: &StateWorkingSet,
        search: usize,
        cursor: usize,
    ) -> Vec<(Style, String)> {
        let block = &parsed.block;
        let offset = parsed.global_span_offset;
        // A command declared in the completion language reads as its readings do.
        if let Some(help) = extern_help(line, parsed, working_set, cursor) {
            return self.extern_signature(&help, working_set, false);
        }
        let active = find_active_call(block, working_set, search, true);
        // A program that runs is the command being typed where it is the innermost one, and it
        // has no signature: what the enclosing `try` or `each` takes is about something else.
        // A word that names none is on its way to a command, and leaves the status as it was.
        let external = innermost_external(block, working_set, search).filter(|external| {
            active
                .as_ref()
                .is_none_or(|active| active.call.span().contains_span(external.span))
                && external_is_resolved(
                    &self.engine_state,
                    &Stack::new(),
                    line,
                    offset,
                    external.program,
                )
        });
        if external.is_some() {
            return vec![];
        }
        // After a `|` what comes next is still to be chosen, and what it will be given says what
        // it can be.
        let before_cursor = &line[..cursor - offset];
        let typed = before_cursor.trim_end();
        if typed.ends_with('|') && !typed.ends_with("||") {
            return self.handed_on(block, working_set, search);
        }
        let Some(active) = active else {
            return vec![];
        };
        let decl = working_set.get_decl(active.call.decl_id);
        // An extern never falls back to its lazily projected `Signature`: show its readings on
        // its head, and nothing once past them.
        if decl.as_extern().is_some() {
            if active.in_head && cursor <= active.call.head.end {
                let (mut atoms, _, _) =
                    cursor::native_atoms(working_set, active.call, active.call.head.end, offset);
                let hole = atoms.len();
                atoms.push(Atom::bare("", cursor..cursor));
                if let Some(help) = describe_atoms(working_set, &atoms, hole, 0)
                    .filter(|help| !help.readings.is_empty())
                {
                    return self.extern_signature(&help, working_set, true);
                }
            }
            return vec![];
        }
        let signature = decl.signature();
        let label = SignatureLabel::new(&signature);
        // A word being typed that starts as a flag does is one, though none is spelt so yet, but
        // not in an argument: the `-` of `each {|f| $f.size -` is a minus.
        let before = Span::new(active.call.head.start, cursor.max(active.call.head.start));
        let written = String::from_utf8_lossy(working_set.get_span_contents(before));
        let word = written
            .rsplit(char::is_whitespace)
            .next()
            .unwrap_or_default();
        let word_start = cursor - word.len();
        let typing_flag = word.starts_with('-')
            && !word[1..].starts_with(|c: char| c.is_ascii_digit())
            && (active.call.arguments.iter()).all(|arg| {
                let span = arg.span();
                matches!(arg, Argument::Named(..))
                    || span.end <= word_start
                    || word_start <= span.start
            });
        let in_flag = active.in_flag(working_set, cursor) || typing_flag;
        let in_head = active.in_head && cursor <= active.call.head.end;

        // A flag says what its value takes; the name of it is right above, and one that is still
        // being typed is the completions' to name.
        if in_flag {
            let Some((_, Some(ty), description)) =
                flag_at(active.call, working_set, &signature, cursor)
            else {
                return vec![];
            };
            let segments = type_parts(&ty, self.styles.types, self.styles.active);
            return self.described(segments, description);
        }

        // In a condition, what it lets through so far.
        if !in_head
            && (active.positional_at(cursor))
                .is_some_and(|arg| matches!(arg.expr, Expr::RowCondition(_)))
        {
            return self.rows_that_pass(block, working_set, cursor);
        }

        let index = active.positionals_before(cursor);
        if !in_head {
            match active.positional_at(cursor).map(|arg| &arg.expr) {
                // A keyword that is written says no more than the line does.
                Some(Expr::Keyword(_)) => return vec![],
                // In a closure, what it is given, which its body is written from; once it is
                // closed, what comes of the call is said instead.
                Some(Expr::Closure(_) | Expr::Block(_))
                    if active.positional_at(cursor).is_some_and(|arg| {
                        let closed = working_set.get_span_contents(arg.span).ends_with(b"}");
                        !closed || cursor < arg.span.end
                    }) =>
                {
                    return self.given_to_closure(active.call, block, working_set);
                }
                Some(Expr::Closure(_) | Expr::Block(_)) => return vec![],
                _ => {}
            }
            // Past the first of a list of them, the next is for the same as the last.
            let fixed = signature.required_positional.len() + signature.optional_positional.len();
            if index > fixed {
                return vec![];
            }
        }
        let Some(first) = label.positional_part(if in_head { 0 } else { index }) else {
            return vec![];
        };
        // What the parameter being typed takes and is for, which a preview need not list.
        let parameter = (!in_head)
            .then(|| signature.get_positional(index))
            .flatten()
            .map(|arg| (shape_label(&arg.shape), arg.desc.clone()));

        // Each part still to come, as it is drawn.
        let mut parts: Vec<Vec<(Style, String)>> = Vec::new();
        for (at, part) in label.parts.into_iter().enumerate().skip(first) {
            if at != first || in_head {
                parts.push(vec![(self.styles.text, part)]);
                continue;
            }
            // The parameter being typed says what it takes inside its brackets:
            // `<condition: bool>`.
            let last = part.char_indices().last().map_or(0, |(at, _)| at);
            let (open, close) = part.split_at(last);
            let mut segments = vec![(self.styles.active, open.to_owned())];
            // A type that is the parameter's name, as `<condition: condition>`, says nothing.
            let named = open.trim_start_matches(['<', '(', '{', '.']);
            if let Some(ty) = parameter
                .as_ref()
                .and_then(|(ty, _)| ty.as_ref())
                .filter(|ty| *ty != named)
            {
                segments.push((self.styles.active, ": ".to_owned()));
                segments.extend(type_parts(ty, self.styles.types, self.styles.active));
            }
            segments.push((self.styles.active, close.to_owned()));
            parts.push(segments);
        }
        // Then what the parameter is for, unless a note says more.
        let description = (!in_head && !self.noted)
            .then(|| parameter.map(|(_, description)| description))
            .flatten()
            .and_then(|description| description.lines().next().map(str::to_owned))
            .filter(|line| !line.is_empty());
        let budget = usize::from(self.columns).saturating_sub(INDENT.len() + 1);
        let mut segments = vec![];
        segments.extend(fit(
            parts,
            (!in_head).then_some(0),
            description,
            budget,
            self.styles.text,
        ));
        segments
    }

    /// The signature of an `extern` call from what its readings expect at the cursor: the slot
    /// being typed and those still to come, a flag's value, the pieces of a word with a grammar,
    /// or the subcommands to choose from. Readings that read the same are said once.
    fn extern_signature(
        &self,
        help: &CallHelp,
        working_set: &StateWorkingSet,
        in_head: bool,
    ) -> Vec<(Style, String)> {
        let catalog = HighlightCatalog(working_set);
        let route_name = help.route.join(" ");
        let decl = help
            .route
            .first()
            .and_then(|head| {
                catalog
                    .family(head)
                    .into_iter()
                    .find(|decl| decl.name == route_name)
            })
            .or_else(|| {
                working_set
                    .find_decl(route_name.as_bytes())
                    .and_then(|id| working_set.get_decl(id).as_extern_arc())
            });
        let slot = |slot: &SlotSummary| {
            let name = &slot.name;
            match (slot.rest, slot.optional) {
                (true, _) => format!("...({name})"),
                (false, true) => format!("({name})"),
                (false, false) => format!("<{name}>"),
            }
        };
        // The part being typed, with what it takes inside its brackets: `<revision: string>`.
        let typed = |part: String, shape: &str| {
            if in_head {
                return vec![(self.styles.text, part)];
            }
            let (open, close) = part.split_at(part.len() - 1);
            let mut segments = vec![(self.styles.active, open.to_owned())];
            if !shape.is_empty() && !open.ends_with(shape) {
                segments.push((self.styles.active, ": ".to_owned()));
                segments.extend(type_parts(shape, self.styles.types, self.styles.active));
            }
            segments.push((self.styles.active, close.to_owned()));
            segments
        };
        // While the name is being typed nothing of what follows is active yet.
        let active = if in_head {
            self.styles.text
        } else {
            self.styles.active
        };
        let plain_parts = |parts: &[Segments]| -> String {
            parts
                .iter()
                .map(|segs| {
                    segs.iter()
                        .map(|(_, text)| text.as_str())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut said: Vec<(Vec<Segments>, String, Option<String>)> = Vec::new();
        for reading in &help.readings {
            let (mut parts, description) = match &reading.active {
                ActiveSlot::Positional(active) => (
                    vec![typed(slot(active), &active.shape)],
                    active.description.clone(),
                ),
                ActiveSlot::FlagValue {
                    spelling,
                    shape,
                    description,
                    optional_attached,
                } => {
                    // The value is named by what it takes: `-t <target-session>`.
                    let named = if shape.is_empty() { "value" } else { shape };
                    let value = if *optional_attached {
                        format!("{spelling}[=({named})]")
                    } else {
                        format!("{spelling} <{named}>")
                    };
                    let (flag, value) = value.split_at(spelling.len());
                    let mut segments = vec![(self.styles.text, flag.to_owned())];
                    segments.extend(typed(value.to_owned(), shape));
                    (vec![segments], description.clone())
                }
                ActiveSlot::Sequence {
                    slot_name,
                    expected,
                    description,
                } => {
                    let mut segments = vec![(active, format!("{slot_name}: "))];
                    segments.extend(type_parts(&expected.join(" | "), self.styles.types, active));
                    (vec![segments], description.clone())
                }
                ActiveSlot::Subcommand { choices } if !choices.is_empty() => {
                    (vec![vec![(active, choices.join(" | "))]], None)
                }
                // Nothing is left to write in order, so what is left are its options.
                ActiveSlot::None | ActiveSlot::OptionName if reading.remaining.is_empty() => {
                    let Some(decl) = decl.as_deref() else {
                        continue;
                    };
                    let mut options: Vec<String> = decl
                        .flags()
                        .map(|flag| option_usage(flag, working_set))
                        .collect();
                    options.dedup();
                    let options: Vec<_> = (options.into_iter())
                        .map(|usage| vec![(self.styles.text, usage)])
                        .collect();
                    if options.is_empty() {
                        continue;
                    }
                    (options, None)
                }
                _ => continue,
            };
            parts.extend(
                (reading.remaining.iter()).map(|rest| vec![(self.styles.text, slot(rest))]),
            );
            let description = description
                .filter(|description| !description.is_empty())
                .or_else(|| Some(reading.description.clone()));
            let key = plain_parts(&parts);
            if !said.iter().any(|(_, earlier, _)| *earlier == key) {
                said.push((parts, key, description));
            }
        }
        let Some((mut parts, _, description)) = said.first().cloned() else {
            return vec![];
        };
        // Other readings at the cursor, after the first: `<src> <dst> │ ...(srcs) <dir>`.
        if let Some((alt_parts, _, _)) = said.get(1) {
            parts.push(vec![(self.styles.text, "│".to_owned())]);
            for alt in alt_parts {
                let plain: String = alt.iter().map(|(_, text)| text.as_str()).collect();
                parts.push(vec![(self.styles.text, plain)]);
            }
            if said.len() > 2 {
                let more = said.len() - 2;
                parts.push(vec![(self.styles.text, format!("│ +{more} more"))]);
            }
        }
        let description = (!in_head && !self.noted)
            .then_some(description)
            .flatten()
            .and_then(|description| description.lines().next().map(str::to_owned))
            .filter(|line| !line.is_empty());
        let budget = usize::from(self.columns).saturating_sub(INDENT.len() + 1);
        fit(
            parts,
            (!in_head).then_some(0),
            description,
            budget,
            self.styles.text,
        )
    }

    /// What the closure at `cursor`, an argument of `call`, is given: the columns of each row of
    /// what is piped in, or its type. Nothing when that is not known.
    fn given_to_closure(
        &self,
        call: &Call,
        block: &Block,
        working_set: &StateWorkingSet,
    ) -> Vec<(Style, String)> {
        let Some((piped, input)) = piped_into(block, working_set, call) else {
            return vec![];
        };
        let Some(ty) = known_rows(&piped.ty).or_else(|| {
            self.rows
                .get(&self.engine_state, &self.stack, &input, rows_of)
        }) else {
            return vec![];
        };
        let mut segments = vec![(self.styles.types, "$in".to_owned())];
        segments.push((self.styles.text, ": ".to_owned()));
        // Each row is what a closure is run on.
        let Some(shape) = self.shape(&ty, true) else {
            return vec![];
        };
        segments.extend(shape);
        segments
    }

    /// How a type reads where the status says what is handed on: the columns of a table or a
    /// record inside its brackets, `table<name, size>`, what a row of a table is as `record<..>`
    /// when `row`, and any other type as it is. `None` for one that says nothing.
    fn shape(&self, ty: &Type, row: bool) -> Option<Vec<(Style, String)>> {
        let around = self.styles.text;
        let (kind, columns) = match ty {
            Type::Table(columns) if !columns.is_empty() => {
                (if row { "record" } else { "table" }, columns)
            }
            Type::Record(columns) if !columns.is_empty() => ("record", columns),
            Type::List(inner) if row && !matches!(**inner, Type::Any) => {
                return self.shape(inner, false);
            }
            Type::Any | Type::Nothing => return None,
            Type::List(inner) if matches!(**inner, Type::Any) => return None,
            ty => return Some(type_parts(&ty.to_string(), self.styles.types, around)),
        };
        let mut segments = vec![
            (self.styles.types, kind.to_owned()),
            (around, "<".to_owned()),
        ];
        for (at, (name, _)) in columns.iter().enumerate() {
            if at > 0 {
                segments.push((around, ", ".to_owned()));
            }
            segments.push((around, name.clone()));
        }
        segments.push((around, ">".to_owned()));
        Some(segments)
    }

    /// `segments` with what they are for after them, as much of its first line as fits.
    fn described(
        &self,
        mut segments: Vec<(Style, String)>,
        description: String,
    ) -> Vec<(Style, String)> {
        if let Some(line) = description.lines().next().filter(|line| !line.is_empty())
            && !self.noted
        {
            push_part(&mut segments, self.styles.text.italic(), line.to_owned());
        }
        segments
    }

    /// How many rows the condition of the pipeline element at `cursor` lets through, or how many
    /// it last did while it does not run, as it does not while it is being written.
    fn rows_that_pass(
        &self,
        block: &Block,
        working_set: &StateWorkingSet,
        cursor: usize,
    ) -> Vec<(Style, String)> {
        let inner = innermost_block(block, working_set, cursor.saturating_sub(1));
        let Some((_, through, input)) = element_at(inner, working_set, cursor) else {
            return vec![];
        };
        let Ok(mut passed) = self.passed.lock() else {
            return vec![];
        };
        if passed.as_ref().is_some_and(|(of, ..)| *of != input) {
            *passed = None;
        }
        let of = self
            .counts
            .get(&self.engine_state, &self.stack, &input, count_of);
        let through = self
            .counts
            .get(&self.engine_state, &self.stack, &through, count_of);
        let fresh = through.zip(of);
        if let Some((through, of)) = fresh {
            *passed = Some((input, through, of));
        }
        let Some((_, count, of)) = *passed else {
            return vec![];
        };
        let mut style = if count == 0 {
            self.styles.active
        } else {
            self.styles.text
        };
        if fresh.is_none() {
            style = self.styles.text.dimmed();
        }
        vec![(style, format!("{count} of {of} rows"))]
    }

    /// What the pipeline before the `|` the cursor comes after gives: its columns, or its type.
    fn handed_on(
        &self,
        block: &Block,
        working_set: &StateWorkingSet,
        search: usize,
    ) -> Vec<(Style, String)> {
        let inner = innermost_block(block, working_set, search);
        let Some(pipeline) = (inner.pipelines.iter().rev()).find(|pipeline| {
            (pipeline.elements.first()).is_some_and(|first| first.expr.span.start <= search)
        }) else {
            return vec![];
        };
        // The element before the pipe, which is the last to end before it.
        let Some((first, element)) = pipeline
            .elements
            .first()
            .zip((pipeline.elements.iter().rev()).find(|element| element.expr.span.end <= search))
        else {
            return vec![];
        };
        let text =
            working_set.get_span_contents(Span::new(first.expr.span.start, element.expr.span.end));
        let text = String::from_utf8_lossy(text).trim().to_owned();
        let declared = Some(&element.expr.ty)
            .filter(|ty| !matches!(ty, Type::Any | Type::Nothing))
            .filter(|ty| match ty {
                Type::Table(columns) | Type::Record(columns) => !columns.is_empty(),
                _ => true,
            })
            .cloned();
        let Some(ty) = declared.or_else(|| {
            self.rows
                .get(&self.engine_state, &self.stack, &text, rows_of)
        }) else {
            return vec![];
        };
        let segments = self.shape(&ty, false).unwrap_or_default();
        if segments.is_empty() {
            return vec![];
        }
        segments
    }

    /// The words at fault in the row conditions of the line: those that say what nushell says
    /// otherwise, the columns the rows do not have, and the operands an operator cannot work on.
    /// With each, the words for what is wrong.
    fn faults_in_conditions(
        &self,
        parsed: &ParsedHighlight,
        working_set: &mut StateWorkingSet,
        cursor: usize,
        line_end: usize,
    ) -> Vec<(Span, String)> {
        let mut calls: Vec<Call> = Vec::new();
        parsed.block.flat_map(
            working_set,
            &|expr: &Expression| match &expr.expr {
                Expr::Call(call)
                    if (call.arguments.iter()).any(|arg| {
                        matches!(arg.expr().map(|e| &e.expr), Some(Expr::RowCondition(_)))
                    }) =>
                {
                    vec![(**call).clone()]
                }
                _ => vec![],
            },
            &mut calls,
        );
        let mut faults = Vec::new();
        for call in &calls {
            let Some(argument) = (call.arguments.iter())
                .filter_map(Argument::expr)
                .find(|arg| matches!(arg.expr, Expr::RowCondition(_)))
            else {
                continue;
            };
            let Expr::RowCondition(block_id) = argument.expr else {
                continue;
            };
            // The parser stops short of what it cannot read, which may be what is at fault. What
            // is being typed is not finished, nor is it wrong yet.
            let rest = Span::new(argument.span.start, line_end);
            let rest = working_set.get_span_contents(rest);
            let mut text = rest[..condition::extent(rest)].to_vec();
            if !(argument.span.start..=argument.span.start + text.len()).contains(&cursor) {
                text.push(b' ');
            }
            let read = (!text.is_empty()).then(|| condition::read(&text)).flatten();
            for slip in read.iter().flat_map(|read| read.slips.iter()) {
                let span = Span::new(
                    argument.span.start + slip.span.start,
                    argument.span.start + slip.span.end,
                );
                faults.push((
                    span,
                    format!("`{}` is written `{}`", slip.written, slip.meant),
                ));
            }
            // A comparison is only judged by the rows it will see, where those are known.
            let Some((rows, comparisons)) =
                self.comparisons_of(block_id, call, parsed, working_set)
            else {
                continue;
            };
            for (mut lhs, mut operator, mut rhs) in comparisons {
                let typing = |span: Span| span.start <= cursor && cursor <= span.end;
                let Some(name) = column_name(&lhs) else {
                    continue;
                };
                if typing(lhs.span) {
                    continue;
                }
                let Some(ty) = column_type(&rows, &name) else {
                    faults.push((lhs.span, format!("the rows have no column `{name}`")));
                    continue;
                };
                if typing(rhs.span) || matches!(rhs.expr, Expr::Garbage) {
                    continue;
                }
                lhs.ty = ty;
                let (_, error) = math_result_type(working_set, &mut lhs, &mut operator, &mut rhs);
                if let Some(error) = error {
                    faults.push((rhs.span, error.headline_and_label()));
                }
            }
        }
        faults
    }

    /// The type of the rows the condition `block_id` of `call` will see, when known, and the
    /// comparisons it makes, looking through `and`, `or` and `not`.
    fn comparisons_of(
        &self,
        block_id: nu_protocol::BlockId,
        call: &Call,
        parsed: &ParsedHighlight,
        working_set: &StateWorkingSet,
    ) -> Option<(Type, Vec<Comparison>)> {
        let (piped, input) = piped_into(&parsed.block, working_set, call)?;
        let rows = known_rows(&piped.ty).or_else(|| {
            self.rows
                .get(&self.engine_state, &self.stack, &input, rows_of)
        })?;
        let first = |id| {
            let block = working_set.get_block(id);
            Some(&block.pipelines.first()?.elements.first()?.expr)
        };
        let mut expr = first(block_id)?;
        // `$in` in a condition has it collected: the condition is a subexpression of that.
        while let Expr::Collect(_, inner) = &expr.expr
            && let Expr::Subexpression(inner_id) = inner.expr
        {
            expr = first(inner_id)?;
        }
        let mut comparisons = Vec::new();
        gather_comparisons(expr, &mut comparisons);
        Some((rows, comparisons))
    }
}

/// `ty`, when it says what columns the rows have.
fn known_rows(ty: &Type) -> Option<Type> {
    (!ty.own_columns().is_empty()).then(|| ty.clone())
}

/// A comparison of a row condition: what is on its left, its operator, what is on its right.
type Comparison = (Expression, Expression, Expression);

/// The comparisons in `expr`, looking through `and`, `or` and `not`.
fn gather_comparisons(expr: &Expression, out: &mut Vec<Comparison>) {
    match &expr.expr {
        Expr::BinaryOp(lhs, operator, rhs) => match operator.expr {
            Expr::Operator(Operator::Boolean(_)) => {
                gather_comparisons(lhs, out);
                gather_comparisons(rhs, out);
            }
            Expr::Operator(_) => out.push(((**lhs).clone(), (**operator).clone(), (**rhs).clone())),
            _ => {}
        },
        Expr::UnaryNot(inner) => gather_comparisons(inner, out),
        _ => {}
    }
}

/// The name of the column `expr` reads, when it is one.
fn column_name(expr: &Expression) -> Option<String> {
    match &expr.expr {
        Expr::FullCellPath(path) if !path.tail.is_empty() => Some(
            (path.tail.iter())
                .map(|member| member.to_string())
                .collect::<Vec<_>>()
                .join("."),
        ),
        _ => None,
    }
}

/// How an option of an `extern` reads in its usage: `-E`, `-t <target-session>`,
/// `--color[=<when>]`, `-I<dir>`, `--files <path>...`.
fn option_usage(flag: &FlagSpec, working_set: &StateWorkingSet) -> String {
    let spelling = flag.text();
    let catalog = HighlightCatalog(working_set);
    // Use the completion engine's shared shape formatter so TypeRef, WithCompletion, OneOf, and
    // sequence shapes all render with their real names rather than raw internal representations.
    let label = |shape: &SyntaxShape| {
        let formatted = call_view::format_shape_label(&catalog, shape);
        if formatted.is_empty() || formatted == "any" || formatted == "nothing" {
            "value".to_owned()
        } else {
            formatted
        }
    };
    let name = |hole: &Hole| {
        (hole.name.as_ref()).map_or_else(|| label(&hole.shape), |name| name.item.clone())
    };
    match &flag.value {
        FlagValue::Switch | FlagValue::Glued { .. } => spelling,
        FlagValue::Value(shape) if flag.optional_attached.is_some() => {
            format!("{spelling}[=<{}>]", label(&shape.item))
        }
        FlagValue::Value(shape) => format!("{spelling} <{}>", label(&shape.item)),
        FlagValue::Variadic(shape) => format!("{spelling} <{}>...", label(&shape.item)),
        FlagValue::Words(holes) => {
            let words: Vec<String> = holes
                .iter()
                .map(|hole| format!("<{}>", name(hole)))
                .collect();
            format!("{spelling} {}", words.join(" "))
        }
    }
}

/// What the readings of the `extern` the cursor is in a call of expect at the cursor, read from
/// the syntax alone: no provider runs for the status. None for any other command.
fn extern_help(
    line: &str,
    parsed: &ParsedHighlight,
    working_set: &StateWorkingSet,
    cursor: usize,
) -> Option<CallHelp> {
    let base = parsed.global_span_offset;
    let file = Span::new(base, base + line.len());
    let (atoms, hole, typed) = match cursor::analyze(working_set, &parsed.block, file, cursor).wants
    {
        Wants::External { head, args } => {
            cursor::external_atoms(working_set, head, args, cursor, base)
        }
        Wants::Arg { call, .. } | Wants::Flag { call, .. } | Wants::FlagValue { call, .. } => {
            working_set.get_decl(call.decl_id).as_extern()?;
            cursor::native_atoms(working_set, call, cursor, base)
        }
        _ => return None,
    };
    describe_atoms(working_set, &atoms, hole, typed).filter(|help| !help.readings.is_empty())
}

/// The pipeline element at `cursor` in `block`, when something is piped into it, with the text of
/// its pipeline through it and the text before it.
fn element_at(
    block: &Block,
    working_set: &StateWorkingSet,
    cursor: usize,
) -> Option<(Span, String, String)> {
    let text = |span: Span| {
        String::from_utf8_lossy(working_set.get_span_contents(span))
            .trim()
            .to_owned()
    };
    block.pipelines.iter().find_map(|pipeline| {
        let elements = &pipeline.elements;
        let index = elements.iter().position(|element| {
            element.expr.span.start <= cursor && cursor <= element.expr.span.end
        })?;
        let first = elements.first()?.expr.span.start;
        let element = elements[index].expr.span;
        let before = elements.get(index.checked_sub(1)?)?.expr.span;
        Some((
            element,
            text(Span::new(first, element.end)),
            text(Span::new(first, before.end)),
        ))
    })
}

/// The pipeline element piped into `call`, in the block it is in, with the text of its pipeline
/// through that element.
fn piped_into<'a>(
    block: &'a Block,
    working_set: &'a StateWorkingSet,
    call: &Call,
) -> Option<(&'a Expression, String)> {
    innermost_block(block, working_set, call.head.start)
        .pipelines
        .iter()
        .find_map(|pipeline| {
            let elements = &pipeline.elements;
            let index = elements
                .iter()
                .position(|element| element.expr.span.contains_span(call.head))?;
            let piped = &elements.get(index.checked_sub(1)?)?.expr;
            let through = Span::new(elements.first()?.expr.span.start, piped.span.end);
            let text = working_set.get_span_contents(through);
            Some((piped, String::from_utf8_lossy(text).trim().to_owned()))
        })
}

/// The type of the column `name` of rows of type `rows`.
fn column_type(rows: &Type, name: &str) -> Option<Type> {
    rows.own_columns()
        .into_iter()
        .find(|(column, _)| column == name)
        .map(|(_, ty)| ty)
}

/// How a parameter of shape `shape` reads in a usage: the shape's name, the choices of a `oneof`
/// as `glob | string`, a closure as `closure`, and nothing for one that takes anything, as an
/// expression does, though the shape is called `variable`.
pub(crate) fn shape_label(shape: &SyntaxShape) -> Option<String> {
    Some(match shape {
        SyntaxShape::Any | SyntaxShape::Nothing | SyntaxShape::MathExpression => return None,
        SyntaxShape::OneOf(shapes) => {
            let mut choices: Vec<String> = Vec::new();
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
        SyntaxShape::List(inner) => match shape_label(inner) {
            Some(inner) => format!("list<{inner}>"),
            None => "list".to_owned(),
        },
        shape => shape.to_string(),
    })
}

/// The flag of `call` at `cursor`, or the one still awaiting its value there, as its name, how
/// its value's shape reads, and its description.
fn flag_at(
    call: &Call,
    working_set: &StateWorkingSet,
    signature: &nu_protocol::Signature,
    cursor: usize,
) -> Option<(String, Option<String>, String)> {
    let at_cursor = call.arguments.iter().find_map(|arg| match arg {
        Argument::Named((long, _, _))
            if arg.span().contains(cursor) || arg.span().end == cursor =>
        {
            signature.get_long_flag(&long.item)
        }
        _ => None,
    });
    let flag = at_cursor.or_else(|| {
        pending_flag_value(call, working_set, cursor)
            .and_then(|flag| find_flag(signature, flag))
            .cloned()
    })?;
    // A switch takes nothing.
    let shape = flag.arg.as_ref().and_then(shape_label);
    Some((format!("--{}", flag.long), shape, flag.desc))
}

/// What is wrong with the line: what to say of it, and the part of the line it is about.
struct Sign {
    note: Option<String>,
    span: Option<std::ops::Range<usize>>,
}

impl reedline::StatusLine for NuStatusLine {
    fn status(&mut self, line: &str, pos: usize, columns: u16, use_ansi_coloring: bool) -> String {
        let sign = self.sign(line, pos);
        let note = sign.and_then(|sign| {
            let on_it =
                (sign.span.as_ref()).is_none_or(|span| (span.start..=span.end).contains(&pos));
            let at = sign.span.map_or(pos, |span| span.start);
            sign.note.filter(|_| on_it).map(|note| (note, at))
        });
        self.noted = note.is_some();
        self.columns = columns;
        let (mut segments, mut anchor) = self.segments(line, pos);
        // What is wrong comes first, while the cursor is on it, and is drawn under the fault.
        if let Some((note, at)) = note {
            segments.insert(0, (self.styles.error, format!("✗ {note}")));
            anchor = at;
        }
        let lead = self.column_of(line, anchor.min(line.len()));
        render(&segments, lead, columns, use_ansi_coloring)
    }
}

impl NuStatusLine {
    /// What is wrong with the line, and what was meant, said while the cursor is on it: an
    /// error behind the word being typed (`ls --hepl `), or a program that is no command
    /// (`crgo build`). The word being typed is the completions' to answer.
    fn sign(&mut self, line: &str, pos: usize) -> Option<Sign> {
        if !self.config.errors || line.trim().is_empty() {
            return None;
        }
        let before_cursor = line.get(..pos)?;
        let parsed = self.parse_cache.parsed(&self.engine_state, line);
        if parsed.skipped_module_load {
            return None;
        }
        let offset = parsed.global_span_offset;
        let typed = before_cursor.trim_end().len();
        let mut working_set = parsed.working_set(&self.engine_state);
        let within_line =
            |span: Span| span.start.saturating_sub(offset)..span.end.saturating_sub(offset);
        // The note goes with the first fault the cursor is on, and all of them are drawn.
        let mark = |faults: Vec<(Span, String)>| -> Option<Sign> {
            let on_it = |span: &Span| span.start <= offset + pos && offset + pos <= span.end;
            let spoken = faults
                .iter()
                .find(|(span, _)| on_it(span))
                .or_else(|| faults.first())?;
            Some(Sign {
                note: Some(spoken.1.clone()),
                span: Some(within_line(spoken.0)),
            })
        };
        let faults =
            self.faults_in_conditions(&parsed, &mut working_set, offset + pos, offset + line.len());
        if !faults.is_empty() {
            return mark(faults);
        }
        if let Some(error) = first_error(&parsed, offset + typed, offset + pos) {
            let note = remedy(error, &working_set).unwrap_or_else(|| error.headline_and_label());
            return mark(vec![(error.span(), note)]);
        }
        // The pipeline element at the cursor failing where what is piped into it does not, as
        // `first 4kb` does on rows: what running the line will say, said before it is run.
        if let Some((element, through, input)) =
            element_at(&parsed.block, &working_set, offset + pos)
            && let Some(failed) =
                self.trials
                    .get(&self.engine_state, &self.stack, &through, failure)
            && self
                .trials
                .get(&self.engine_state, &self.stack, &input, failure)
                .is_none()
        {
            return mark(vec![(arguments_of(element, &working_set), failed)]);
        }
        // A program that names nothing that runs, unless it is the word being typed: the cursor
        // at its end with nothing after it.
        let shapes = nu_parser::flatten_block(&working_set, &parsed.block);
        let (head, word) = shapes.into_iter().find_map(|(_, shape)| {
            let FlatShape::External(head) = shape else {
                return None;
            };
            let word = line.get(within_line(*head))?;
            let typing = head.end == offset + pos && line[pos..].trim().is_empty();
            (!typing && !word.is_empty()).then(|| (*head, word.to_owned()))
        })?;
        let resolves = |word: &str| {
            let span = Span::new(head.start, head.start + word.len());
            external_is_resolved(&self.engine_state, &Stack::new(), line, offset, span)
        };
        let slip = !resolves(&word)
            || (word != word.to_lowercase()
                && self.programs.meant(&self.engine_state, &word).as_deref()
                    == Some(word.to_lowercase().as_str()));
        if !slip || word.contains(std::path::is_separator) {
            return None;
        }
        let note = match self.programs.meant(&self.engine_state, &word) {
            Some(meant) => format!("`{word}` is no command: `{meant}`?"),
            None => format!("`{word}` is no command"),
        };
        mark(vec![(head, note)])
    }
}

/// The command each word that names none was most likely meant to be, by the word: worked out
/// once, from the commands of the engine and the programs on `PATH`.
#[derive(Default)]
struct Programs {
    meant: std::collections::HashMap<String, Option<String>>,
}

impl Programs {
    /// The command two edits at most from `word`, a swap counting as one, case aside.
    fn meant(&mut self, engine_state: &EngineState, word: &str) -> Option<String> {
        if let Some(meant) = self.meant.get(word) {
            return meant.clone();
        }
        let letters = |text: &str| -> Vec<String> {
            text.to_lowercase()
                .graphemes(true)
                .map(str::to_owned)
                .collect()
        };
        let typed = letters(word);
        let paths = engine_state
            .get_env_var("PATH")
            .and_then(|path| path.as_list().ok())
            .map(|dirs| {
                dirs.iter()
                    .filter_map(|dir| dir.coerce_str().ok().map(|dir| dir.into_owned()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let on_path = paths
            .iter()
            .filter_map(|dir| std::fs::read_dir(dir).ok())
            .flat_map(|dir| {
                dir.filter_map(Result::ok)
                    .filter_map(|entry| entry.file_name().into_string().ok())
            });
        let internal = engine_state
            .get_decls_sorted(false)
            .into_iter()
            .map(|(name, _)| String::from_utf8_lossy(&name).into_owned())
            .filter(|name| !name.contains(' '));
        let meant = internal
            .chain(on_path)
            .filter(|name| name != word)
            .map(|name| (damerau_levenshtein(&typed, &letters(&name)), name))
            .filter(|(slips, _)| *slips <= 2)
            .min_by(|(a, x), (b, y)| a.cmp(b).then_with(|| x.len().cmp(&y.len())))
            .map(|(_, name)| name);
        self.meant.insert(word.to_owned(), meant.clone());
        meant
    }
}

/// The `parts` of a signature joined by spaces, and what the parameter being typed is for after
/// them, fitted to `budget` columns so that what matters stays on the row: what the parameter is
/// for goes first when there is no room for all of it, then the parts farthest from the one being
/// typed, `emphasized` (the end of the signature, while the command's name is), each run of them
/// standing as one `…`. The command's name and the part being typed stay; what still does not fit
/// is cut at the end, as any status is.
fn fit(
    parts: Vec<Vec<(Style, String)>>,
    emphasized: Option<usize>,
    description: Option<String>,
    budget: usize,
    text: Style,
) -> Vec<(Style, String)> {
    let width = |cells: &[(Style, String)]| -> usize {
        cells.iter().map(|(_, text)| shown_text(text).width()).sum()
    };
    let widths: Vec<usize> = parts.iter().map(|part| width(part)).collect();
    let mut kept = vec![true; parts.len()];
    // Spaces between kept parts, and an ellipsis and a space for each run left out.
    let total = |kept: &[bool]| -> usize {
        let mut sum = 0;
        let mut out = false;
        for (index, keep) in kept.iter().enumerate() {
            match (keep, out) {
                (true, _) => {
                    sum += widths[index] + usize::from(index > 0);
                    out = false;
                }
                (false, false) => {
                    sum += 2;
                    out = true;
                }
                (false, true) => {}
            }
        }
        sum
    };
    let description =
        description.filter(|description| total(&kept) + GAP.len() + description.width() <= budget);
    let focus = emphasized.unwrap_or(0);
    while total(&kept) > budget {
        let farthest = (1..parts.len())
            .filter(|&index| kept[index] && Some(index) != emphasized)
            .max_by_key(|&index| (index.abs_diff(focus), index));
        let Some(farthest) = farthest else {
            break;
        };
        kept[farthest] = false;
    }

    let mut segments = Vec::new();
    let mut out = false;
    for (index, part) in parts.into_iter().enumerate() {
        if kept[index] {
            if index > 0 {
                segments.push((text, " ".to_owned()));
            }
            segments.extend(part);
            out = false;
        } else if !out {
            segments.push((text, " …".to_owned()));
            out = true;
        }
    }
    if let Some(description) = description {
        push_part(&mut segments, text.italic(), description);
    }
    segments
}

/// A type as it reads, `int | filesize` or `list<string>`, in parts: the names of types in
/// `types`, and what joins them, the `|` between choices and the brackets and colons of a
/// collection, in `around`, so that each choice stands apart.
pub(crate) fn type_parts(ty: &str, types: Style, around: Style) -> Vec<(Style, String)> {
    let mut parts: Vec<(Style, String)> = Vec::new();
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
fn push_part(segments: &mut Vec<(Style, String)>, style: Style, part: String) {
    if !segments.is_empty() {
        segments.push((style, GAP.to_string()));
    }
    segments.push((style, part));
}

/// The part of the pipeline element `element` after its command: what running it said is wrong
/// is rarely the name. All of it when it is only a name.
fn arguments_of(element: Span, working_set: &StateWorkingSet) -> Span {
    let text = working_set.get_span_contents(element);
    match text.iter().position(u8::is_ascii_whitespace) {
        Some(at) => {
            let rest = &text[at..];
            let blank = rest.iter().take_while(|c| c.is_ascii_whitespace()).count();
            Span::new(element.start + at + blank, element.end)
        }
        None => element,
    }
}

/// The error to show: the first one not about the text still being typed.
/// None while the line is unfinished, as the validator judges it.
///
/// An error touching the cursor is in the token being typed. One saying
/// something is missing, found between the end of the typed text (`typed`)
/// and the cursor, is about the token that comes next: `str substring `
/// lacks its range only until it is typed.
fn first_error(parsed: &ParsedHighlight, typed: usize, cursor: usize) -> Option<&ParseError> {
    if is_incomplete(&parsed.errors) {
        return None;
    }
    parsed.errors.iter().find(|error| {
        let span = error.span();
        let at_cursor = span.start <= cursor && cursor <= span.end;
        let next_token = awaits_input(error) && span.start <= cursor && typed <= span.end;
        !(at_cursor || next_token)
    })
}

/// What to write instead of what `error` is about, where that is plain: the flag a misspelt one
/// was meant to be.
fn remedy(error: &ParseError, working_set: &StateWorkingSet) -> Option<String> {
    let ParseError::UnknownFlag(command, flag, ..) = error else {
        return None;
    };
    let decl_id = working_set.find_decl(command.as_bytes())?;
    let signature = working_set.get_decl(decl_id).signature();
    // The parser names the flag without its dashes, `hepl` for `--hepl`.
    let dashed = |name: &str| match name.chars().count() {
        1 => format!("-{name}"),
        _ => format!("--{name}"),
    };
    // Two slips at most, a swap of two letters counting as one, as completion corrects typos.
    let typed = flag.trim_start_matches('-');
    let letters = |text: &str| text.graphemes(true).map(str::to_owned).collect::<Vec<_>>();
    let meant = (signature.named.iter())
        .filter_map(|named| named.long_name())
        .map(|name| (damerau_levenshtein(&letters(typed), &letters(name)), name))
        .filter(|(slips, _)| *slips <= 2)
        .min_by_key(|(slips, _)| *slips)?
        .1;
    Some(format!(
        "`{command}` has no flag `{}`: `{}`?",
        dashed(typed),
        dashed(meant)
    ))
}

/// Whether `error` says the line stops short of something it needs.
fn awaits_input(error: &ParseError) -> bool {
    matches!(
        error,
        ParseError::MissingPositional(..)
            | ParseError::KeywordMissingArgument(..)
            | ParseError::MissingFlagParam(..)
            | ParseError::MissingRequiredFlag(..)
            | ParseError::MissingType(..)
            | ParseError::IncompleteMathExpression(..)
            | ParseError::Expected(..)
            | ParseError::ExpectedWithStringMsg(..)
            | ParseError::ExpectedKeyword(..)
    )
}

/// An external command call and where it is.
struct ExternalAt {
    span: Span,
    /// The program, without the `^` that may precede it.
    program: Span,
}

/// The innermost external call whose span contains `pos`, but for those in the parameters of a
/// closure being typed. Calls nest in pre-order, so the last one found is the innermost.
fn innermost_external(
    block: &Block,
    working_set: &StateWorkingSet,
    pos: usize,
) -> Option<ExternalAt> {
    let mut found = Vec::new();
    block.flat_map(
        working_set,
        &|expr: &Expression| match &expr.expr {
            Expr::ExternalCall(head, _) if expr.span.contains(pos) => {
                let text = working_set.get_span_contents(head.span);
                let name = text.strip_prefix(b"^").unwrap_or(text);
                vec![(
                    expr.span,
                    ExternalAt {
                        span: expr.span,
                        program: Span::new(head.span.end - name.len(), head.span.end),
                    },
                )]
            }
            _ => vec![],
        },
        &mut found,
    );
    let mut params = Vec::new();
    block.flat_map(
        working_set,
        &|expr: &Expression| {
            let in_params = in_closure_params(expr, working_set, pos);
            vec![expr.span].into_iter().filter(|_| in_params).collect()
        },
        &mut params,
    );
    found
        .into_iter()
        .rev()
        .find(|(span, _)| !params.iter().any(|params| params.contains_span(*span)))
        .map(|(_, external)| external)
}

/// The block that `pos` is in at the pipeline element of `block` it is at, a closure, block or
/// subexpression of that element and so on inward, or `block` itself.
fn innermost_block<'a>(
    block: &'a Block,
    working_set: &'a StateWorkingSet,
    pos: usize,
) -> &'a Block {
    path_at(block, working_set, pos)
        .into_iter()
        .rev()
        .find_map(|(_, expr)| {
            if !expr.span.contains(pos) {
                return None;
            }
            let (Expr::Block(id) | Expr::Closure(id) | Expr::Subexpression(id)) = &expr.expr else {
                return None;
            };
            let text = working_set.get_span_contents(expr.span);
            let closing = match text.first() {
                Some(b'{') => Some(b'}'),
                Some(b'(') => Some(b')'),
                _ => None,
            };
            let on_bracket = closing.is_some_and(|c| {
                pos == expr.span.start
                    || (text.len() > 1 && text.last() == Some(&c) && pos + 1 == expr.span.end)
            });
            (!on_bracket).then(|| working_set.get_block(*id).as_ref())
        })
        .unwrap_or(block)
}

/// The pipeline element of `block` at `pos`: the last to start at or before it.
fn element_before(block: &Block, pos: usize) -> Option<&PipelineElement> {
    let starts_before = |span: Span| span.start <= pos;
    let pipeline = block.pipelines.iter().rev().find(|pipeline| {
        (pipeline.elements.first()).is_some_and(|element| starts_before(element.expr.span))
    })?;
    (pipeline.elements.iter())
        .rev()
        .find(|element| starts_before(element.expr.span))
}

/// The type of the pipeline element at `pos` (or the last one before it) in
/// the innermost closure, block or subexpression around `pos`, if the parser
/// knows more than `any`. None after a `;` that ends the pipeline: nothing
/// flows into the next one. A newline doesn't end it here, as a `|` on the
/// next line continues it.
fn output_type<'a>(
    block: &'a Block,
    working_set: &'a StateWorkingSet,
    pos: usize,
) -> Option<(Span, &'a Type)> {
    let block = innermost_block(block, working_set, pos);
    let element = element_before(block, pos)?;
    let end = element.expr.span.end;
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
    Some((element.expr.span, &element.expr.ty))
        .filter(|(_, ty)| !matches!(ty, Type::Any | Type::Nothing))
}

/// Draws `segments` from `lead` columns in, or as far in as leaves room for them, cut to fit in
/// `columns` with an ellipsis, so the status line stays on one row. Styles apply only with
/// `use_ansi_coloring`, and escapes the text carries itself, as a preview of `ansi red` does,
/// are dropped: the row draws its own styles only. Control characters show as [`shown_text`]
/// writes them, so the width is the width of what shows.
fn render(
    segments: &[(Style, String)],
    lead: usize,
    columns: u16,
    use_ansi_coloring: bool,
) -> String {
    if segments.is_empty() {
        return String::new();
    }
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
    // Under what it is about, moved back toward the edge as far as it must be to fit, but
    // never closer than the indent that sets it apart from output.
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
    /// A copy of the REPL's engine state with an interrupt flag of its own,
    /// made on the first preview of the prompt.
    engine_state: Option<Arc<EngineState>>,
    /// The interrupt flag of `engine_state`, set when a paint gives up.
    interrupt: Arc<AtomicBool>,
    /// The thread of the last evaluation, which may still run after the
    /// paint stopped waiting for it.
    worker: Option<JoinHandle<()>>,
    /// The last line asked about and its preview, so moving the cursor
    /// doesn't evaluate the line again.
    last: Option<(String, Option<String>)>,
}

impl Default for ConstPreview {
    fn default() -> Self {
        Self {
            budget: PREVIEW_BUDGET,
            engine_state: None,
            interrupt: Arc::default(),
            worker: None,
            last: None,
        }
    }
}

impl ConstPreview {
    /// The value of `line`, which parsed as `parsed`, when it is built from
    /// const commands and evaluates within the budget.
    fn preview(
        &mut self,
        line: &str,
        parsed: &ParsedHighlight,
        working_set: &StateWorkingSet,
        repl_engine_state: &EngineState,
    ) -> Option<String> {
        if let Some((last_line, preview)) = &self.last
            && last_line == line
        {
            return preview.clone();
        }
        let preview = if parsed.errors.is_empty() && is_previewable(&parsed.block, working_set) {
            if self.is_busy() {
                // An interrupted evaluation still runs: show nothing for now
                // and evaluate this line on a later paint.
                return None;
            }
            self.evaluate(parsed, repl_engine_state)
        } else {
            None
        };
        self.last = Some((line.to_string(), preview.clone()));
        preview
    }

    /// Whether the last evaluation still runs. One that panicked has ended.
    fn is_busy(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
    }

    /// Evaluates `parsed` on a thread of its own and waits `budget` for the
    /// value, then interrupts the evaluation and gives up on it.
    fn evaluate(
        &mut self,
        parsed: &ParsedHighlight,
        repl_engine_state: &EngineState,
    ) -> Option<String> {
        self.interrupt.store(false, Ordering::Relaxed);
        let engine_state = self
            .engine_state
            .get_or_insert_with(|| {
                let mut engine_state = repl_engine_state.clone();
                engine_state.set_signals(Signals::new(self.interrupt.clone()));
                Arc::new(engine_state)
            })
            .clone();

        let (sender, receiver) = mpsc::channel();
        let block = parsed.block.clone();
        let delta = parsed.delta.clone();
        let worker = thread::Builder::new()
            .name("status line preview".into())
            .stack_size(PREVIEW_STACK_SIZE)
            .spawn(move || {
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
            })
            .ok()?;
        self.worker = Some(worker);

        match receiver.recv_timeout(self.budget) {
            Ok(preview) => preview,
            Err(_) => {
                self.interrupt.store(true, Ordering::Relaxed);
                None
            }
        }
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
        ShellError, Signature,
        engine::{Call, Command, Stack},
        record,
    };
    use rstest::rstest;

    /// A status line over the default commands, with every part on, colored
    /// hints and a preview that waits as long as the evaluation takes.
    fn status_line(config: StatusLineConfig) -> NuStatusLine {
        status_line_with("", config)
    }

    /// A status line as [`status_line`] makes it, with `source` parsed into the engine first.
    fn status_line_with(source: &str, config: StatusLineConfig) -> NuStatusLine {
        let mut engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        let mut working_set = StateWorkingSet::new(&engine_state);
        nu_parser::parse(&mut working_set, None, source.as_bytes(), false);
        assert!(
            working_set.parse_errors.is_empty(),
            "{:?}",
            working_set.parse_errors
        );
        let delta = working_set.render();
        engine_state.merge_delta(delta).expect("the source merges");
        // The programs the status line finds are the ones on the engine's `PATH`.
        let path = std::env::var("PATH").unwrap_or_default();
        engine_state.add_env_var("PATH".into(), Value::test_string(path));
        let mut status_line = NuStatusLine::new(
            Arc::new(engine_state),
            Arc::new(Stack::new()),
            LineParseCache::default(),
            config,
            StatusStyles::new(
                Style::new().fg(Color::DarkGray),
                Style::new().fg(Color::Red),
            ),
        );
        status_line.preview.budget = Duration::from_secs(60);
        status_line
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

    /// The status for `line` with the cursor at its end, as text.
    fn status(config: StatusLineConfig, line: &str) -> String {
        shown(&mut status_line(config), line)
    }

    /// What the sign for `line`, with the cursor at its end, says it means; empty with no sign.
    fn note(config: StatusLineConfig, line: &str) -> String {
        (status_line(config).sign(line, line.len()))
            .and_then(|sign| sign.note)
            .unwrap_or_default()
    }

    /// What `status_line` shows for `line` with the cursor at its end.
    fn shown(status_line: &mut NuStatusLine, line: &str) -> String {
        shown_at(status_line, line, line.len())
    }

    /// What `status_line` shows for `line` with the cursor at byte `pos`.
    fn shown_at(status_line: &mut NuStatusLine, line: &str, pos: usize) -> String {
        let (segments, _) = status_line.segments(line, pos);
        segments.into_iter().map(|(_, text)| text).collect()
    }

    #[rstest]
    #[case::the_first_parameter("str substring ", "<range>")]
    #[case::what_is_ahead_of_it("str replace ", "<find: string> <replace>")]
    #[case::a_written_one_is_gone("str replace a ", "<replace: string | closure>")]
    #[case::an_optional_one("ls | first ", "(rows: int | filesize)")]
    #[case::the_first_of_a_list("ls | select ", "...(rest: cell-path)")]
    #[case::in_the_name_what_it_will_take("sort-by", "...(comparator)")]
    fn the_status_starts_at_the_parameter_being_typed(#[case] line: &str, #[case] start: &str) {
        let said = status(only("signature"), line);
        assert!(said.starts_with(start), "{said}");
        assert!(!said.contains("{flags}"), "{said}");
    }

    #[rstest]
    #[case::the_rest_of_a_list("ls | select name type ")]
    #[case::a_program("cargo build")]
    #[case::a_program_in_a_closure("ls | each {|f| $f.name | cargo")]
    #[case::a_keyword_that_is_written("let x = ")]
    #[case::a_flag_being_typed("ls --al")]
    #[case::a_switch("ls --all")]
    #[case::past_the_last_parameter("ls | length ")]
    fn what_the_line_says_already_is_not_said_again(#[case] line: &str) {
        assert_eq!(status(only("signature"), line), "");
    }

    #[test]
    fn a_flag_says_what_its_value_takes() {
        let said = status(only("signature"), "into datetime --format ");
        assert!(said.starts_with("string   Specify"), "{said}");
    }

    #[rstest]
    #[case::a_table("[[a b]; [1 2]] | ", "table<a, b>")]
    #[case::a_record("{a: 1, b: 2} | ", "record<a, b>")]
    #[case::a_list("[1 2] | ", "list<int>")]
    fn what_a_pipe_hands_on_is_said(#[case] line: &str, #[case] said: &str) {
        assert_eq!(status(only("signature"), line), said);
    }

    #[test]
    fn a_closure_is_told_what_it_is_given() {
        let said = status(only("signature"), "[[a b]; [1 2]] | each { ");
        assert_eq!(said, "$in: record<a, b>");
    }

    #[test]
    fn a_closed_closure_is_done_with() {
        let mut status_line = status_line(StatusLineConfig {
            preview: false,
            ..StatusLineConfig::default()
        });
        let said = shown(&mut status_line, "[[a b]; [1 2]] | each { $in.a }");
        assert!(
            !said.contains("$in:") && !said.contains("closure"),
            "{said}"
        );
    }

    /// What `status_line` comes to show for `line`, once what it runs off the paint is done.
    fn settled(status_line: &mut NuStatusLine, line: &str) -> String {
        (0..400)
            .find_map(|_| {
                let said = shown(status_line, line);
                if said.is_empty() {
                    std::thread::sleep(Duration::from_millis(5));
                    return None;
                }
                Some(said)
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_condition_says_how_many_rows_pass() {
        let mut status_line = status_line(only("signature"));
        let rows = "[[size name]; [1kb a] [2kb b] [3kb c]] | where";
        let line = format!("{rows} size > 1kb");
        let mut said = settled(&mut status_line, &line);
        // The count is of the rows handed in, known once both have run.
        for _ in 0..400 {
            if said.starts_with("2 of 3") {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            said = shown(&mut status_line, &line);
        }
        assert_eq!(said, "2 of 3 rows");
        // Chained, it is still the whole condition.
        let line = format!("{rows} size > 1kb and name == b");
        for _ in 0..400 {
            said = shown(&mut status_line, &line);
            if said.starts_with("1 of 3") {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(said, "1 of 3 rows");
        // While it does not run, what it last let through stays.
        let said = shown(&mut status_line, &format!("{rows} size > 1kb and name =="));
        assert_eq!(said, "1 of 3 rows");
    }

    /// The part of `line` a sign is about and what its note says, once it has settled.
    fn marks_of(line: &str) -> (Vec<String>, String) {
        let mut status_line = status_line(only("errors"));
        let sign = (0..400).find_map(|_| {
            let sign = status_line.sign(line, line.len());
            if sign.is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
            sign
        });
        let Some(sign) = sign else {
            return (Vec::new(), String::new());
        };
        let marks = (sign.span.iter())
            .map(|mark| line[mark.clone()].to_owned())
            .collect();
        (marks, sign.note.unwrap_or_default())
    }

    #[test]
    fn what_is_wrong_in_a_condition_is_marked_where_it_is() {
        let rows = "[[size name]; [1kb a]] | where";
        let (marks, note) = marks_of(&format!("{rows} name = a "));
        assert_eq!(marks, ["="], "{note}");
        assert!(note.contains("`==`"), "{note}");

        let (marks, _) = marks_of(&format!("{rows} name == a && size > 1kb "));
        assert_eq!(marks, ["&&"]);

        let (marks, _) = marks_of(&format!("{rows} size > 'big' and name == a "));
        assert_eq!(marks, ["'big'"]);

        // The first of a chain is said.
        let (marks, _) = marks_of(&format!("{rows} size > 'big' and siz == 1 "));
        assert_eq!(marks, ["'big'"]);

        // What is being typed is not wrong yet.
        let mut status_line = status_line(only("errors"));
        let line = format!("{rows} siz");
        for _ in 0..20 {
            assert!(status_line.sign(&line, line.len()).is_none());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_narrow_row_keeps_the_parameter_being_typed() {
        let mut status_line = status_line(only("signature"));
        let line = "str replace ";
        let drawn = reedline::StatusLine::status(&mut status_line, line, line.len(), 30, false);
        assert!(drawn.contains("<find"), "{drawn}");
        assert!(drawn.width() <= 30, "{drawn}");
    }

    #[test]
    fn a_signature_too_long_for_the_row_keeps_its_name_and_the_part_being_typed() {
        let text = Style::new();
        let part = |text_: &str| vec![(text, text_.to_owned())];
        let parts = || {
            vec![
                part("if"),
                part("<cond>"),
                part("<then_block>"),
                part("(else <else_expression>)"),
            ]
        };
        let shown = |segments: Vec<(Style, String)>| -> String {
            segments.into_iter().map(|(_, text)| text).collect()
        };
        let all = fit(
            parts(),
            Some(1),
            Some("Condition to check.".into()),
            200,
            text,
        );
        assert_eq!(
            shown(all),
            "if <cond> <then_block> (else <else_expression>)   Condition to check."
        );
        // What the parameter is for goes first, then what is farthest from it.
        let fitted = shown(fit(
            parts(),
            Some(1),
            Some("Condition to check.".into()),
            30,
            text,
        ));
        assert_eq!(fitted, "if <cond> <then_block> …");
        let fitted = shown(fit(parts(), Some(2), None, 20, text));
        assert_eq!(fitted, "if … <then_block> …");
    }

    #[test]
    fn an_element_that_fails_on_what_is_piped_in_is_signed_before_it_runs() {
        let mut status_line = status_line(only("errors"));
        // The first paint starts the run and shows nothing of it; one after it is done shows it.
        let mut sign_of = |line: &str| {
            (0..400).find_map(|_| {
                let sign = status_line.sign(line, line.len());
                if sign.is_none() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                sign
            })
        };
        let sign = sign_of("[[size]; [1kb]] | first 4kb").expect("a sign");
        let note = sign.note.unwrap_or_default();
        assert!(note.contains("binary"), "{note}");
        assert_eq!(sign.span, Some(24..27), "the argument, not the command");
        assert!(sign_of("[[size]; [1kb]] | first 1").is_none());
    }

    #[test]
    fn a_misspelt_flag_behind_the_cursor_is_named_with_the_one_meant() {
        assert_eq!(
            note(only("errors"), "ls --hepl "),
            "`ls` has no flag `--hepl`: `--help`?"
        );
    }

    #[test]
    fn deeply_nested_closures_and_subexpressions_are_read_quickly() {
        let depth = 40;
        let line = format!(
            "{}ls | length{}",
            "ls | each {|x| (".repeat(depth),
            ") }".repeat(depth)
        );
        let before = line.len() - ") }".len() * depth;
        let started = nu_utils::time::Instant::now();
        let shown = thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(move || {
                let mut status_line = status_line(StatusLineConfig::default());
                (0..=line.len())
                    .filter(|&pos| line.is_char_boundary(pos))
                    .for_each(|pos| {
                        shown_at(&mut status_line, &line, pos);
                    });
                shown_at(&mut status_line, &line, before)
            })
            .expect("the test thread starts")
            .join()
            .expect("the test thread doesn't panic");
        drop(shown);
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
    }

    #[rstest]
    #[case::still_typing_the_token(r#"let x: int = "a""#, "")]
    #[case::token_finished(r#"let x: int = "a" "#, "Type mismatch: expected int, found string")]
    #[case::argument_not_typed_yet("str substring ", "")]
    #[case::argument_skipped(
        "str substring | str length",
        "Missing required positional argument: missing range"
    )]
    #[case::label_restates_the_headline(
        "[1 2] | str downcase | ls",
        "Command does not support list<int> input"
    )]
    #[case::unfinished_block("if true {", "")]
    #[case::parse_time_eval("hide $env.bar ", "Not a constant: Value is not a parse-time constant")]
    #[case::parse_time_eval_cause_in_the_label(
        "const y = 1.. | last 2 ",
        "Incorrect value: Range must be bounded"
    )]
    #[case::first_label_names_the_duplicate(
        "const c = ('a-b' | split column '-' col col) ",
        "Record field or table column used twice: col: field redefined here"
    )]
    fn errors_wait_for_the_text_being_typed(#[case] line: &str, #[case] expected: &str) {
        // An error is a sign at the end of the line, which says it, not the status text.
        assert_eq!(status(only("errors"), line), "");
        assert_eq!(note(only("errors"), line), expected);
    }

    #[rstest]
    #[case::pipeline_end("[1 2 3] | math sum", "→ number")]
    #[case::after_a_pipe(
        "ls | ",
        "→ table<name: string, type: string, size: filesize, modified: datetime>"
    )]
    #[case::after_a_semicolon("[1 2 3]; ", "")]
    #[case::semicolon_in_a_comment("[1 2 3] # a;b", "→ list<int>")]
    #[case::unknown("ls | get name", "")]
    fn type_of_the_pipeline_at_the_cursor(#[case] line: &str, #[case] expected: &str) {
        assert_eq!(status(only("type"), line), expected);
    }

    /// The type comes from the block the cursor is in, or on its closing
    /// bracket from the block around it, as the signature does. `before` is
    /// the text before the cursor.
    #[rstest]
    #[case::in_a_closure("ls | update name {|r| [1 2] | math sum", " }", "→ number")]
    #[case::in_an_unclosed_closure("ls | update name {|r| [1 2] | math sum", "", "→ number")]
    #[case::after_a_pipe_in_a_closure("ls | update name {|r| [1 2] | ", "}", "→ list<int>")]
    #[case::after_the_closure("ls | update name {|r| [1 2] | math sum }", "", "")]
    #[case::in_a_subexpression("([1 2] | math sum", " | into string)", "→ number")]
    #[case::value_of_a_let("let x = [1 2] | math sum", "", "→ number")]
    fn type_of_the_innermost_pipeline(
        #[case] before: &str,
        #[case] after: &str,
        #[case] expected: &str,
    ) {
        let line = format!("{before}{after}");
        let mut status_line = status_line(only("type"));
        assert_eq!(shown_at(&mut status_line, &line, before.len()), expected);
    }

    #[rstest]
    #[case::inside_a_char("é", 1)]
    #[case::past_the_end("ls", 3)]
    fn cursor_off_the_line_shows_nothing(#[case] line: &str, #[case] pos: usize) {
        let mut status_line = status_line(StatusLineConfig::default());
        assert_eq!(shown_at(&mut status_line, line, pos), "");
    }

    #[rstest]
    #[case::const_commands(r#""a,b" | split row ",""#, "= [a, b]")]
    #[case::arithmetic("1 + 2", "= 3")]
    #[case::control_characters(r#""a\t\u{85}b" | str trim"#, r"= a\t\u{85}b")]
    #[case::link_ending_in_bel(r#""\e]8;;http://a\u{7}" + "link""#, "= link")]
    #[case::stray_bel(r#""a\u{7}b" | str trim"#, "= ab")]
    #[case::input_ends_at_a_semicolon("[1 2 3]; describe", "= nothing")]
    #[case::literal(r#""abc""#, "")]
    #[case::not_const("ls | length", "")]
    fn preview_of_a_const_line(#[case] line: &str, #[case] expected: &str) {
        assert_eq!(status(only("preview"), line), expected);
    }

    #[test]
    fn preview_past_its_budget_is_not_shown() {
        let mut status_line = status_line(only("preview"));
        status_line.preview.budget = Duration::ZERO;

        assert_eq!(shown(&mut status_line, "1..1000000 | math sum"), "");
        if let Some(worker) = status_line.preview.worker.take() {
            worker.join().expect("the preview doesn't panic");
        }
    }

    #[test]
    fn interrupted_preview_has_no_value() {
        let mut engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        engine_state.set_signals(Signals::new(Arc::new(AtomicBool::new(true))));
        let parsed = LineParseCache::default().parsed(&engine_state, "1..1000000 | math sum");

        let preview = evaluate_const_line(&engine_state, &parsed.block, &parsed.delta);
        assert_eq!(preview, None);
    }

    /// `math abs` returns a stream at once, so the interrupt lands while the
    /// const collects it.
    #[test]
    fn const_interrupted_while_collected_is_an_error() {
        let mut engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        let interrupt = Arc::new(AtomicBool::new(false));
        engine_state.set_signals(Signals::new(interrupt.clone()));
        let interrupter = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            interrupt.store(true, Ordering::Relaxed);
        });

        let line = "const xs = 1..100000000000 | math abs";
        let parsed = LineParseCache::default().parsed(&engine_state, line);
        interrupter.join().expect("the interrupter doesn't panic");
        assert!(
            parsed
                .errors
                .iter()
                .any(|error| error.to_string().contains("interrupted")),
            "{:?}",
            parsed.errors
        );
    }

    /// Like [`const_interrupted_while_collected_is_an_error`], with the
    /// preview collecting the stream: part of it is no value to show.
    #[test]
    fn preview_interrupted_while_collected_has_no_value() {
        let mut engine_state =
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
        let interrupt = Arc::new(AtomicBool::new(false));
        engine_state.set_signals(Signals::new(interrupt.clone()));
        let parsed = LineParseCache::default().parsed(&engine_state, "1..100000000000 | math abs");
        let interrupter = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            interrupt.store(true, Ordering::Relaxed);
        });

        let preview = evaluate_const_line(&engine_state, &parsed.block, &parsed.delta);
        interrupter.join().expect("the interrupter doesn't panic");
        assert_eq!(preview, None);
    }

    /// Const evaluation recurses for each level of nesting, deeper than the
    /// default 2 MiB stack of a thread holds here.
    #[test]
    fn deeply_nested_line_previews() {
        let depth = 64;
        let line = format!("{}1 + 1{}", "(".repeat(depth), ")".repeat(depth));
        // The line is parsed on a thread as roomy as the REPL's main one.
        let shown = thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || status(only("preview"), &line))
            .expect("the test thread starts")
            .join()
            .expect("the test thread doesn't panic");
        assert_eq!(shown, "= 2");
    }

    /// A const command with a bug.
    #[derive(Clone)]
    struct Panics;

    impl Command for Panics {
        fn name(&self) -> &str {
            "panics"
        }

        fn signature(&self) -> Signature {
            Signature::build("panics").input_output_type(Type::Nothing, Type::Int)
        }

        fn description(&self) -> &str {
            "Panics when it runs."
        }

        fn is_const(&self) -> bool {
            true
        }

        fn run(
            &self,
            _: &EngineState,
            _: &mut Stack,
            _: &Call,
            _: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            panic!("a const command with a bug")
        }

        fn run_const(
            &self,
            _: &StateWorkingSet,
            _: &mut Stack,
            _: &Call,
            _: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            panic!("a const command with a bug")
        }
    }

    #[test]
    fn panic_in_a_preview_is_caught() {
        let mut status_line = status_line(only("preview"));
        let mut engine_state = (*status_line.engine_state).clone();
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(Box::new(Panics));
        let delta = working_set.render();
        engine_state
            .merge_delta(delta)
            .expect("the command is added");
        status_line.engine_state = Arc::new(engine_state);

        assert_eq!(shown(&mut status_line, "panics"), "");
        let worker = status_line
            .preview
            .worker
            .take()
            .expect("the line was evaluated");
        assert!(worker.join().is_ok(), "the panic left the worker");
    }

    #[test]
    fn line_asked_about_while_busy_is_evaluated_later() {
        let mut status_line = status_line(only("preview"));
        let (release, wait) = mpsc::channel::<()>();
        status_line.preview.worker = Some(thread::spawn(move || {
            let _ = wait.recv();
        }));

        assert_eq!(shown(&mut status_line, "1 + 2"), "");
        drop(release);
        if let Some(worker) = status_line.preview.worker.take() {
            worker.join().expect("the stand-in worker doesn't panic");
        }
        assert_eq!(shown(&mut status_line, "1 + 2"), "= 3");
    }

    #[test]
    fn preview_is_cut_past_any_row() {
        // `[1, 2, 3, …, 20000]` is over 120,000 characters.
        let preview = status(only("preview"), "1..20000 | math abs");
        assert_eq!(
            preview.graphemes(true).count(),
            "= ".len() + PREVIEW_GRAPHEMES
        );
    }

    #[test]
    fn a_use_not_loaded_hides_errors() {
        // `$X` comes from the module, which the parse doesn't load.
        assert_eq!(note(only("errors"), "use ./consts.nu *; $X + 1"), "");
        assert_eq!(note(only("errors"), "$X + 1"), "Variable not found");
    }

    #[test]
    fn disabled_parts_show_nothing() {
        let config = StatusLineConfig {
            errors: false,
            signature: false,
            output_type: false,
            preview: false,
            ..StatusLineConfig::default()
        };
        assert_eq!(status(config, "[1 2 3] | math sum"), "");
    }

    #[test]
    fn render_cuts_to_the_width_with_an_ellipsis() {
        let segments = vec![(Style::new(), "abcdefghij".to_string())];

        assert_eq!(render(&segments, 0, 20, false), "  abcdefghij");
        assert_eq!(render(&segments, 0, 12, false), "  abcdefghij");
        assert_eq!(render(&segments, 0, 10, false), "  abcdefg…");
    }

    #[test]
    fn render_draws_under_what_it_is_about_while_it_fits() {
        let segments = vec![(Style::new(), "abcd".to_string())];

        assert_eq!(render(&segments, 6, 20, false), "      abcd");
        // Moved back only as far as it must be to fit.
        assert_eq!(
            render(&segments, 18, 20, false),
            format!("{}abcd", " ".repeat(16))
        );
        // Never closer to the edge than the indent.
        assert_eq!(render(&segments, 0, 20, false), "  abcd");
    }

    #[rstest]
    #[case::the_next_parameter("signature", "ls | first ", 11)]
    #[case::the_word_being_typed("signature", "ls | first 3", 11)]
    #[case::the_element_it_types("type", "ls | length", 5)]
    #[case::the_whole_line_it_evaluates("preview", "1 + 2", 0)]
    fn the_status_is_drawn_under_what_it_is_about(
        #[case] part: &str,
        #[case] line: &str,
        #[case] anchor: usize,
    ) {
        let (segments, at) = status_line(only(part)).segments(line, line.len());
        assert!(!segments.is_empty(), "{line}");
        assert_eq!(at, anchor, "{line}");
    }

    const ANNOTATE_AND_ATTACH: &str = r#"
        type target-session = string
        type ssh-target = [ (user: string "@")? host: string ]
        # Annotate file lines with commit information
        extern "git annotate" [
            -b  # Show blank SHA-1 for boundary commits
            (revision: string)?  # The revision to annotate at
            file: path  # The file to annotate
        ]
        # Attach to a session
        @alias [attach a]
        extern "tmux attach-session" [
            -c: directory  # Working directory of the session
            -E  # Do not apply update-environment
            -t: target-session  # Session to attach to
        ]
        # Connect to remote host
        extern ssh [
            destination: ssh-target  # Remote destination
        ]
        # Copy files
        extern mycp [
            source: path  # Source file
            dest: path  # Destination file
        ]
        # Copy multiple files into a directory
        extern mycp [
            -t: directory  # Target directory
            ...sources: path  # Source files
        ]
        # Single-argument tool with no flags
        extern single [
            item: string  # The item
        ]
    "#;

    #[rstest]
    #[case::its_positionals_not_a_generic_rest(
        "git annotate ",
        "(revision: string) <file>   The revision to annotate at"
    )]
    #[case::the_one_after("git annotate HEAD~1 ", "<file: path>   The file to annotate")]
    #[case::on_the_head_without_trailing_space("git annotate", "(revision) <file>")]
    #[case::its_options_when_it_takes_nothing_else(
        "tmux attach-session ",
        "-c <directory> -E -t <target-session>   Attach to a session"
    )]
    #[case::on_flag_only_head_never_falls_back_to_external_arg(
        "tmux attach-session",
        "-c <directory> -E -t <target-session>"
    )]
    #[case::the_value_of_an_option(
        "tmux attach-session -t ",
        "-t <target-session>   Session to attach to"
    )]
    #[case::via_alias("tmux attach -t ", "-t <target-session>   Session to attach to")]
    #[case::sequence_slot_before_separator(
        "ssh ",
        "<destination: ssh-target>   Remote destination"
    )]
    #[case::sequence_slot_inside_word(
        "ssh bob@",
        "destination: <host: string> | \"@\"   Remote destination"
    )]
    #[case::alternative_reading_is_shown(
        "mycp ",
        "<source: path> <dest> │ ...(sources: path)   Source file"
    )]
    #[case::past_all_positionals_shows_remaining_options(
        "git annotate HEAD file extra ",
        "-b   Annotate file lines with commit information"
    )]
    #[case::past_all_readings_without_flags_never_falls_back_to_external_arg("single one two ", "")]
    fn an_extern_reads_as_its_readings_do(#[case] line: &str, #[case] expected: &str) {
        let mut status_line = status_line_with(ANNOTATE_AND_ATTACH, only("signature"));
        let said = shown(&mut status_line, line);
        assert_eq!(said, expected, "{line}");
        assert!(
            !said.contains("external-argument"),
            "never fall back to lazily projected Signature: {said}"
        );
    }

    #[test]
    fn wrapped_extern_reads_the_inner_command_readings() {
        let mut status_line = status_line_with(ANNOTATE_AND_ATTACH, only("signature"));
        let mut engine_state = (*status_line.engine_state).clone();
        crate::completions::declared::register_shipped_wrappers(&mut engine_state);
        status_line.engine_state = Arc::new(engine_state);
        assert_eq!(
            shown(&mut status_line, "sudo git annotate HEAD~1 "),
            "<file: path>   The file to annotate"
        );
        assert_eq!(
            shown(&mut status_line, "sudo FOO=1 git annotate HEAD~1 "),
            "<file: path>   The file to annotate"
        );
        assert_eq!(
            shown(&mut status_line, "env FOO=1 tmux attach-session -t "),
            "-t <target-session>   Session to attach to"
        );
    }

    #[test]
    fn nested_pipeline_and_closure_status_aligns_with_the_element_it_describes() {
        use nu_protocol::engine::PromptContents;

        let mut status_line = status_line(StatusLineConfig {
            preview: false,
            ..StatusLineConfig::default()
        });
        status_line
            .engine_state
            .prompt_state
            .set_contents(PromptContents {
                left: Some("\x1b[32m~/work\x1b[0m\n".into()),
                indicator: Some("❯ ".into()),
                multiline: Some("::: ".into()),
                ..Default::default()
            });

        let line = "ls | each { try { cd $in.name | cargo clean } }";

        // After outer `ls | `, table columns draw at prompt (2) + col 5 = 7.
        let after_outer_pipe = "ls | ".len();
        let (segs, anchor) = status_line.segments(line, after_outer_pipe);
        let text: String = segs.into_iter().map(|(_, t)| t).collect();
        assert_eq!(text, "table<name, type, size, modified>");
        assert_eq!(anchor, 5);
        let drawn =
            reedline::StatusLine::status(&mut status_line, line, after_outer_pipe, 120, false);
        assert_eq!(
            drawn,
            format!("{}table<name, type, size, modified>", " ".repeat(7))
        );

        // Inside `each { `, `$in` aligns under the cursor inside the closure (col 12 -> screen col 14).
        let in_each = "ls | each { ".len();
        let (segs, anchor) = status_line.segments(line, in_each);
        let text: String = segs.into_iter().map(|(_, t)| t).collect();
        assert_eq!(text, "$in: record<name, type, size, modified>");
        assert_eq!(anchor, in_each);
        let drawn = reedline::StatusLine::status(&mut status_line, line, in_each, 120, false);
        assert_eq!(
            drawn,
            format!("{}$in: record<name, type, size, modified>", " ".repeat(14))
        );

        // At end of line (after outer closing `}`), closed closure does not leak `$in:` or `<closure>`.
        assert_eq!(shown(&mut status_line, line), "");

        // Unclosed inner `cd $in.name | ` must NOT leak outer `ls`'s `table<...>`!
        let unclosed_cd_pipe = "ls | each { try { cd $in.name | ";
        assert_eq!(shown(&mut status_line, unclosed_cd_pipe), "");

        // Nested inner `ls | ` inside `try` inside `each` aligns under the inner pipe's cursor,
        // NOT col 2 and NOT the outer `ls`!
        let nested_ls = "ls | each { try { ls | cargo clean } }";
        let after_inner_pipe = "ls | each { try { ls | ".len();
        let (segs, anchor) = status_line.segments(nested_ls, after_inner_pipe);
        let text: String = segs.into_iter().map(|(_, t)| t).collect();
        assert_eq!(text, "table<name, type, size, modified>");
        assert_eq!(anchor, after_inner_pipe);
        let drawn =
            reedline::StatusLine::status(&mut status_line, nested_ls, after_inner_pipe, 120, false);
        assert_eq!(
            drawn,
            format!(
                "{}table<name, type, size, modified>",
                " ".repeat(2 + after_inner_pipe)
            )
        );

        // Unspaced pipe `ls|` anchors under `|` (col 2 -> screen col 4), not under `ls` (col 0).
        let unspaced = "ls|";
        let (_, anchor) = status_line.segments(unspaced, unspaced.len());
        assert_eq!(anchor, 2);

        // Unspaced call after `{`: `ls | each {try` anchors under `try` (col 11), not `{` (col 10).
        let unspaced_call = "ls | each {try";
        let (_, anchor) = status_line.segments(unspaced_call, unspaced_call.len());
        assert_eq!(anchor, 11);

        // Multiline buffer aligns against multiline indicator (`::: `, width 4).
        let multiline = "ls |\n  first ";
        let drawn =
            reedline::StatusLine::status(&mut status_line, multiline, multiline.len(), 120, false);
        let leading_spaces = drawn.len() - drawn.trim_start_matches(' ').len();
        assert_eq!(leading_spaces, 4 + "  first ".len(), "{drawn:?}");

        // Indicator containing a newline resets the margin to column 0 before measuring.
        status_line
            .engine_state
            .prompt_state
            .set_contents(PromptContents {
                left: Some("~/long/path".into()),
                indicator: Some("\n>> ".into()),
                ..Default::default()
            });
        let drawn = reedline::StatusLine::status(&mut status_line, "ls | ", 5, 120, false);
        let leading_spaces = drawn.len() - drawn.trim_start_matches(' ').len();
        assert_eq!(leading_spaces, 3 + 5, "{drawn:?}");
    }

    #[test]
    fn render_drops_escapes_in_the_text() {
        let style = Style::new().fg(Color::DarkGray);
        let segments = vec![(style, "\x1b[31mhot\x1b[0m".to_string())];

        assert_eq!(render(&segments, 0, 20, false), "  hot");
        assert_eq!(
            render(&segments, 0, 20, true),
            format!("  {}", style.paint("hot"))
        );
        assert_eq!(render(&segments, 0, 4, false), "  h…");
        // The escapes take no room: `hot` fills the row exactly.
        assert_eq!(render(&segments, 0, 5, false), "  hot");
    }

    #[test]
    fn render_measures_control_characters_as_written() {
        let segments = vec![(Style::new(), "a\u{7f}\u{85}\tb\r\n".to_string())];

        // `a\u{7f}\u{85}\tb\r\n` fills 20 columns, so a row of 22 exactly.
        assert_eq!(render(&segments, 0, 22, false), r"  a\u{7f}\u{85}\tb\r\n");
        assert_eq!(render(&segments, 0, 21, false), r"  a\u{7f}\u{85}\tb\r…");
    }

    #[test]
    fn render_measures_graphemes_as_it_cuts() {
        // Lam-alef is one column as a string, two as graphemes.
        let lam_alef = "\u{644}\u{627}";
        assert_eq!(lam_alef.width(), 1);
        let segments = vec![(Style::new(), lam_alef.repeat(2))];

        assert_eq!(render(&segments, 0, 5, false), format!("  {lam_alef}…"));
    }

    #[rstest]
    #[case::signature(
        "signature",
        "str substring ",
        "<range> ...(rest)   The indexes to substring [start end]."
    )]
    #[case::preview_of_colored_text("preview", r#"(ansi red) + "hot""#, "= hot")]
    fn colors_follow_use_ansi_coloring(
        #[case] part: &str,
        #[case] line: &str,
        #[case] plain: &str,
    ) {
        let mut status_line = status_line(only(part));
        let mut draw = |use_ansi_coloring| {
            reedline::StatusLine::status(&mut status_line, line, line.len(), 100, use_ansi_coloring)
        };

        assert_eq!(draw(false).trim_start(), plain);
        let colored = draw(true);
        assert!(colored.contains('\x1b'));
        assert_eq!(strip_ansi_unlikely(&colored).trim_start(), plain);
    }

    /// The styles of a `color_config` holding only `entries`, as a theme
    /// that replaces it does.
    fn styles_from(entries: &[(&str, Value)]) -> StatusStyles {
        let config = Config {
            color_config: entries
                .iter()
                .map(|(key, value)| (key.to_string(), value.clone()))
                .collect(),
            ..Config::default()
        };
        let mut engine_state = EngineState::new();
        engine_state.set_config(config);
        let stack = Stack::new();
        let style_computer = StyleComputer::from_config(&engine_state, &stack);
        StatusStyles::from_config(engine_state.get_config(), &style_computer)
    }

    #[test]
    fn styles_come_from_color_config() {
        let error = record! {
            "fg" => Value::test_string("yellow"),
            "attr" => Value::test_string("b"),
        };
        let styles = styles_from(&[
            ("status_line", Value::test_string("blue")),
            ("status_line_error", Value::test_record(error)),
        ]);

        assert_eq!(styles.text, Style::new().fg(Color::Blue));
        assert_eq!(
            styles.active,
            Style::new().fg(Color::Blue).bold().underline()
        );
        assert_eq!(styles.error, Style::new().fg(Color::Yellow).bold());
    }

    #[test]
    fn styles_not_set_are_the_status_line_own_and_red() {
        // Not the dark gray of the history hints, which would be taken for the same thing.
        let hints = Style::new().fg(Color::DarkGray);
        let styles = styles_from(&[("hints", Value::test_string("dark_gray"))]);

        assert_eq!(styles.text, StatusStyles::default_text());
        assert_ne!(styles.text, hints);
        assert_eq!(styles.active, styles.text.bold().underline());
        assert_eq!(styles.error, Style::new().fg(Color::Red));
    }
}
