//! The REPL's status line: a row under the line being edited that says what the line does not
//! already say, drawn under the text it is about.

use crate::{
    completions::{
        catch_completion_panic, condition,
        declared::{HighlightCatalog, extern_help_of},
        host::{self, LatestSlot},
        on_demand::{OnDemand, Wait, with_modules},
        rank::nearest,
    },
    signature_help::{SignatureLabel, find_active_call, in_closure_params},
    syntax_highlight::{LineParseCache, ParsedHighlight, quiet_path},
    validation::is_incomplete,
};
use nu_ansi_term::{Color, Style};
use nu_color_config::{StyleComputer, get_shape_color};
use nu_completion::{ActiveSlot, CallHelp, Declarations, SlotSummary, Stop};
use nu_parser::{
    FlatShape, TokenContents,
    cursor::{self, Wants, find_flag, pending_flag_value},
    lex, math_result_type,
};
use nu_protocol::{
    Config, OptionalValue, ParseError, PipelineData, Span, StatusLineConfig, SyntaxShape, Type,
    Value,
    ast::{Argument, Block, Call, Expr, Expression, FlagRef, Operator, Slot, Traverse, path_at},
    engine::{EngineState, Stack, StateDelta, StateWorkingSet},
    eval_const::eval_const_subexpression,
};
use nu_utils::strip_ansi_unlikely;
use reedline::{Prompt, PromptEditMode, PromptHelixMode, PromptViMode};
use std::{
    borrow::Cow,
    collections::HashMap,
    ops::Range,
    sync::{Arc, OnceLock, mpsc},
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const PREVIEW_BUDGET: Duration = Duration::from_millis(25);
const PREVIEW_GRAPHEMES: usize = u16::MAX as usize;
const GAP: &str = "   ";
/// The most choices the status line spells out; past them it names the slot, as the menu lists them.
const MAX_CHOICES: usize = 3;
const INDENT: &str = "  ";

type Segments = Vec<(Style, String)>;

/// The [`reedline::StatusLine`] of the REPL, built for each prompt.
pub(crate) struct NuStatusLine {
    /// The engine state given, which the completion modules a line names are loaded over.
    base: Arc<EngineState>,
    /// The engine state of the line being described: `base`, with the modules it names.
    engine_state: Arc<EngineState>,
    on_demand: Option<Arc<OnDemand>>,
    stack: Arc<Stack>,
    parse_cache: LineParseCache,
    config: StatusLineConfig,
    styles: StatusStyles,
    preview: ConstPreview,
    programs: Programs,
    /// The `PATH` of the session, read once a prompt as the highlighter reads it.
    path: OnceLock<Option<String>>,
}

/// What one paint of the status line knows before it says anything: how many columns its row
/// has, and whether a note about a fault takes the room a description would have.
#[derive(Clone, Copy)]
struct Paint {
    columns: u16,
    noted: bool,
}

impl Default for Paint {
    fn default() -> Self {
        Self {
            columns: u16::MAX,
            noted: false,
        }
    }
}

/// How the parts of the status line are drawn.
pub(crate) struct StatusStyles {
    pub(crate) text: Style,
    pub(crate) active: Style,
    pub(crate) error: Style,
    pub(crate) types: Style,
}

impl StatusStyles {
    pub(crate) fn new(text: Style, error: Style) -> Self {
        let active = text.bold().underline();
        Self {
            text,
            active,
            error,
            types: active,
        }
    }

    pub(crate) fn with_types(self, types: Style) -> Self {
        Self {
            types: types.foreground.map_or(self.active, |c| self.active.fg(c)),
            ..self
        }
    }

    /// The color of the status line when `color_config.status_line` is not set: blue, apart
    /// from the dark gray of `hints`, so that the two are not taken for each other.
    pub(crate) const DEFAULT_COLOR: Color = Color::Blue;

    pub(crate) fn default_text() -> Style {
        Style::new().fg(Self::DEFAULT_COLOR)
    }

    /// The styles `color_config` sets: `status_line`, `status_line_error`, and
    /// `status_line_type`, whose color is `shape_type`'s when it is not set, so that a type has
    /// one color in the line and under it.
    pub(crate) fn from_config(config: &Config, style_computer: &StyleComputer) -> Self {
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

    pub(crate) fn text_style(engine_state: &EngineState, stack: &Stack, config: &Config) -> Style {
        Self::from_config(config, &StyleComputer::from_config(engine_state, stack)).text
    }
}

struct Sign {
    note: String,
    /// The part of the line the note is about.
    span: Range<usize>,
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

impl reedline::StatusLine for NuStatusLine {
    fn status(&mut self, line: &str, pos: usize, columns: u16, use_ansi_coloring: bool) -> String {
        self.engine_state = with_modules(self.on_demand.as_ref(), &self.base, line, Wait::No);
        let pos = line.floor_char_boundary(pos.min(line.len()));
        let note = (self.sign(line, pos))
            .filter(|sign| (sign.span.start..=sign.span.end).contains(&pos))
            .map(|sign| (sign.note, sign.span.start));
        let paint = Paint {
            columns,
            noted: note.is_some(),
        };
        let (mut segments, mut anchor) = self.segments(line, pos, paint);
        if let Some((note, at)) = note {
            segments.insert(0, (self.styles.error, format!("✗ {note}")));
            anchor = at;
        }
        render(
            &segments,
            self.column_of(line, anchor.min(line.len()), columns),
            columns,
            use_ansi_coloring,
        )
    }
}

impl NuStatusLine {
    pub(crate) fn new(
        engine_state: Arc<EngineState>,
        stack: Arc<Stack>,
        parse_cache: LineParseCache,
        config: StatusLineConfig,
        styles: StatusStyles,
    ) -> Self {
        Self {
            base: Arc::clone(&engine_state),
            engine_state,
            on_demand: None,
            stack,
            parse_cache,
            config,
            styles,
            preview: ConstPreview::default(),
            programs: Programs::default(),
            path: OnceLock::new(),
        }
    }

    /// Describe each line with the completion modules it names, from `on_demand`, once they
    /// land.
    #[must_use]
    pub(crate) fn loading_on_demand(mut self, on_demand: Arc<OnDemand>) -> Self {
        self.on_demand = Some(on_demand);
        self
    }

    /// The `PATH` programs are found on, as the highlighter finds them.
    fn paths(&self) -> Option<&str> {
        self.path
            .get_or_init(|| quiet_path(&self.engine_state, &self.stack))
            .as_deref()
    }

    /// When trailing characters after `pos` consist solely of auto-pair closing delimiters that
    /// either form an empty newly-opened pair around `pos` or trigger a parse error reaching
    /// `pos`, analyze `&line[..pos]` so auto-paired `()`, `[]`, `{}`, or `""` never show a false
    /// `✗` error or hide active slot help.
    fn effective_line<'a>(&self, line: &'a str, pos: usize) -> &'a str {
        let Some(tail) = line.get(pos..) else {
            return line;
        };
        if !is_auto_pair_tail(tail) {
            return line;
        }
        if is_empty_pair_at(line, pos) {
            return &line[..pos];
        }
        let parsed = self.parse_cache.parsed(&self.engine_state, line);
        let at = parsed.global_span_offset + pos;
        if parsed.errors.iter().any(|err| err.span().end >= at) {
            &line[..pos]
        } else {
            line
        }
    }

    fn segments(&mut self, line: &str, pos: usize, paint: Paint) -> (Segments, usize) {
        let line = self.effective_line(line, pos);
        if line.trim().is_empty() {
            // The REPL highlights the empty line first, which replaces the cached parse. This
            // covers callers that skip the highlighter.
            self.preview.last = None;
            return (vec![], 0);
        }
        let Some(before_cursor) = line.get(..pos) else {
            return (vec![], 0);
        };
        let boundary = before_cursor
            .char_indices()
            .rev()
            .find(|&(_, c)| c.is_whitespace() || "|;{([".contains(c));
        let mut anchor = match boundary {
            Some((at, '|' | ';')) if at + 1 == pos => at,
            Some((at, c)) => at + c.len_utf8(),
            None => 0,
        };
        let parsed = self.parse_cache.parsed(&self.engine_state, line);
        let (offset, typed) = (parsed.global_span_offset, before_cursor.trim_end().len());
        let ws = parsed.working_set(&self.engine_state);

        let mut segments = Vec::new();
        // While a command's name is typed the menu offers commands: what the call takes and
        // gives is said once a word follows the name.
        if let Some(search) = typed.checked_sub(1).map(|i| offset + i)
            && !find_active_call(&parsed.block, &ws, search, true)
                .is_some_and(|a| a.in_head && offset + pos <= a.call.head.end)
        {
            if self.config.signature {
                segments.extend(self.signature(line, &parsed, &ws, search, offset + pos, paint));
            }
            if self.config.output_type
                && !paint.noted
                && segments.is_empty()
                && let Some((element, ty)) = output_type(&parsed.block, &ws, search)
                && !matches!(ty, Type::List(inner) if matches!(**inner, Type::Any))
                && !matches!(ty, Type::OneOf(_))
            {
                segments.push((self.styles.text, format!("→ {ty}")));
                anchor = element.start.saturating_sub(offset);
            }
        }
        if self.config.preview
            && !parsed.skipped_module_load
            && let Some(val) = self.preview.preview(&parsed, &ws, &self.engine_state)
        {
            if segments.is_empty() {
                anchor = 0;
            }
            push_part(&mut segments, self.styles.text, format!("= {val}"));
        }
        (segments, anchor)
    }

    fn column_of(&self, line: &str, anchor: usize, columns: u16) -> usize {
        let anchor = line.floor_char_boundary(anchor.min(line.len()));
        let prompt = crate::NushellPrompt::shared(self.engine_state.prompt_state.clone());
        let row_start = line[..anchor].rfind('\n').map_or(0, |at| at + 1);
        let margin = if row_start == 0 {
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
        visual_column(&margin, &line[row_start..anchor], columns)
    }

    /// Format a bracketed slot (`<name>`, `(name)`, `-t <shape>`) with its active type inside the
    /// closing bracket, preserving UTF-8 character boundaries via `char_indices().next_back()`.
    fn typed_slot(&self, part: String, shape: Option<&str>, strip_name: bool) -> Segments {
        let (open, close) = part.split_at(part.char_indices().next_back().map_or(0, |(at, _)| at));
        let mut segments = vec![(self.styles.active, open.to_owned())];
        let named = open.trim_start_matches(['<', '(', '{', '.']);
        // A choice of more values than the line spells out is the menu's to list.
        if let Some(ty) = shape.filter(|ty| {
            !ty.is_empty()
                && ty.matches('|').count() < MAX_CHOICES
                && !(if strip_name {
                    *ty == named
                } else {
                    open.ends_with(*ty)
                })
        }) {
            segments.push((self.styles.active, ": ".to_owned()));
            segments.extend(type_parts(ty, self.styles.types, self.styles.active));
        }
        segments.push((self.styles.active, close.to_owned()));
        segments
    }

    fn fit_with_desc(&self, parts: Vec<Segments>, desc: Option<String>, paint: Paint) -> Segments {
        let description = (!paint.noted)
            .then(|| desc?.lines().next().map(first_sentence))
            .flatten()
            .filter(|l| !l.is_empty());
        let budget = usize::from(paint.columns).saturating_sub(3);
        fit(parts, Some(0), description, budget, self.styles.text)
    }

    fn signature(
        &self,
        line: &str,
        parsed: &ParsedHighlight,
        ws: &StateWorkingSet,
        search: usize,
        cursor: usize,
        paint: Paint,
    ) -> Segments {
        let (block, offset) = (&parsed.block, parsed.global_span_offset);
        let site = cursor::analyze(ws, block, Span::new(offset, offset + line.len()), cursor);
        if let Some(help) = extern_help_of(&site.wants, ws, cursor, offset) {
            return self.extern_signature(&help, ws, paint);
        }
        let active = find_active_call(block, ws, search, true);
        if innermost_external(block, ws, search).is_some_and(|(ext_span, prog)| {
            active
                .as_ref()
                .is_none_or(|a| a.call.span().contains_span(ext_span))
                && self.parse_cache.external_is_resolved(
                    &self.engine_state,
                    &self.stack,
                    line,
                    offset,
                    prog,
                    self.paths(),
                )
        }) {
            return vec![];
        }
        let typed = line[..cursor - offset].trim_end();
        if typed.ends_with('|') && !typed.ends_with("||") {
            return self.handed_on(block, ws, search);
        }
        let Some(active) = active else { return vec![] };
        let decl = ws.get_decl(active.call.decl_id);
        if decl.as_extern().is_some() {
            return vec![];
        }

        let signature = decl.signature();
        let typing_flag = matches!(
            &site.wants,
            Wants::Call { call, slot: Slot::FlagName | Slot::FlagValue(_), .. }
                if std::ptr::eq(*call, active.call)
        );
        if active.in_flag(ws, cursor) || typing_flag {
            let Some((Some(ty), desc)) = flag_at(active.call, ws, &signature, cursor) else {
                return vec![];
            };
            let mut segments = type_parts(&ty, self.styles.types, self.styles.active);
            if let Some(first) = desc
                .lines()
                .next()
                .filter(|l| !l.is_empty() && !paint.noted)
            {
                push_part(&mut segments, self.styles.text.italic(), first.to_owned());
            }
            return segments;
        }
        let index = active.positionals_before(cursor);
        if let Some(arg) = active.positional_at(cursor) {
            match &arg.expr {
                Expr::Keyword(_) => return vec![],
                Expr::Closure(_) | Expr::Block(_) => {
                    let open = !ws.get_span_contents(arg.span).ends_with(b"}");
                    return if open || cursor < arg.span.end {
                        self.given_to_closure(active.call, block, ws)
                    } else {
                        vec![]
                    };
                }
                _ => {}
            }
        }
        if index > signature.required_positional.len() + signature.optional_positional.len() {
            return vec![];
        }

        let label = SignatureLabel::new(&signature);
        let Some(first) = label.positional_part(index) else {
            return vec![];
        };
        let param =
            (signature.get_positional(index)).map(|a| (shape_label(&a.shape), a.desc.clone()));
        let ty = param.as_ref().and_then(|(t, _)| t.as_deref());
        let parts = label
            .parts
            .into_iter()
            .enumerate()
            .skip(first)
            .map(|(at, part)| {
                if at == first {
                    self.typed_slot(part, ty, true)
                } else {
                    vec![(self.styles.text, part)]
                }
            });
        self.fit_with_desc(parts.collect(), param.map(|(_, d)| d), paint)
    }

    fn extern_signature(&self, help: &CallHelp, ws: &StateWorkingSet, paint: Paint) -> Segments {
        let route_name = help.route.join(" ");
        if let Some(ActiveSlot::Unexpected { word, option }) =
            help.readings.first().map(|r| &r.active)
        {
            let msg = if *option {
                format!("✗ `{word}` is no option of `{route_name}`")
            } else {
                format!("✗ `{word}` is one more word than `{route_name}` takes")
            };
            return vec![(self.styles.error, msg)];
        }
        let catalog = HighlightCatalog(ws);
        let has_flags = help
            .route
            .first()
            .and_then(|h| catalog.family(h).into_iter().find(|d| d.name == route_name))
            .or_else(|| {
                ws.find_decl(route_name.as_bytes())
                    .and_then(|id| ws.get_decl(id).as_extern_arc())
            })
            .is_some_and(|d| d.flags().next().is_some());
        let slot_text = |s: &SlotSummary| match (s.rest, s.optional) {
            (true, _) => format!("...({})", s.name),
            (false, true) => format!("({})", s.name),
            (false, false) => format!("<{}>", s.name),
        };
        let text_part = |t: String| vec![(self.styles.text, t)];
        let plain = |s: &Segments| s.iter().map(|(_, t)| t.as_str()).collect::<String>();
        let active = self.styles.active;
        let choosing = help
            .readings
            .iter()
            .any(|r| matches!(r.active, ActiveSlot::Subcommand { .. }));
        let mut said: Vec<(Vec<Segments>, String, Option<String>)> = Vec::new();
        for reading in &help.readings {
            if choosing && !matches!(reading.active, ActiveSlot::Subcommand { .. }) {
                continue;
            }
            let (mut parts, desc) = match &reading.active {
                ActiveSlot::Positional(a) => {
                    let slot = self.typed_slot(slot_text(a), Some(&a.shape), false);
                    (vec![slot], a.description.clone())
                }
                ActiveSlot::FlagValue {
                    spelling,
                    shape,
                    description,
                    optional,
                } => {
                    let named = if shape.is_empty() { "value" } else { shape };
                    let val = match optional {
                        Some(OptionalValue::Attached) => format!("[=({named})]"),
                        Some(OptionalValue::Next) => format!(" [<{named}>]"),
                        None => format!(" <{named}>"),
                    };
                    let mut segs = text_part(spelling.clone());
                    segs.extend(self.typed_slot(val, Some(shape), false));
                    (vec![segs], description.clone())
                }
                ActiveSlot::Sequence {
                    slot_name,
                    form,
                    active: parts,
                    description,
                    ..
                } if !form.is_empty() => {
                    // How the word is written, the parts that may come next standing out.
                    let mut segs = text_part(format!("{slot_name}: "));
                    segs.extend(form.iter().map(|p| {
                        let next = p.part.is_some_and(|part| parts.contains(&part));
                        let style = if next { active } else { self.styles.text };
                        (style, p.text.clone())
                    }));
                    (vec![segs], description.clone())
                }
                ActiveSlot::Sequence {
                    slot_name,
                    shape,
                    expected,
                    description,
                    ..
                } if expected.len() > MAX_CHOICES => {
                    // The menu lists the choices; the status line names the slot.
                    let slot = self.typed_slot(format!("<{slot_name}>"), Some(shape), false);
                    (vec![slot], description.clone())
                }
                ActiveSlot::Sequence {
                    slot_name,
                    expected,
                    description,
                    ..
                } => {
                    let mut segs = vec![(active, format!("{slot_name}: "))];
                    segs.extend(type_parts(&expected.join(" | "), self.styles.types, active));
                    (vec![segs], description.clone())
                }
                ActiveSlot::Body {
                    slot_name,
                    description,
                    ..
                } => {
                    let rest = self.typed_slot("...(arguments)".to_owned(), None, false);
                    (
                        vec![text_part(slot_name.clone()), rest],
                        description.clone(),
                    )
                }
                ActiveSlot::Subcommand { choices } if !choices.is_empty() => (
                    vec![self.typed_slot("<subcommand>".to_owned(), None, false)],
                    None,
                ),
                // An option being typed: the menu lists them, and the line shows where they stand
                // among the positionals still to come.
                ActiveSlot::OptionName if has_flags => {
                    (vec![vec![(active, "[options]".to_owned())]], None)
                }
                ActiveSlot::None if reading.remaining.is_empty() && has_flags => {
                    (vec![text_part("[options]".to_owned())], None)
                }
                _ => continue,
            };
            parts.extend(reading.remaining.iter().map(|r| text_part(slot_text(r))));
            // What the command does, when the readings left agree on it.
            let description = desc.filter(|d| !d.is_empty()).or_else(|| {
                (!matches!(reading.active, ActiveSlot::Subcommand { .. })
                    && help
                        .readings
                        .iter()
                        .all(|r| r.description == reading.description))
                .then(|| reading.description.clone())
            });
            let key = parts.iter().map(plain).collect::<Vec<_>>().join(" ");
            let extends = |l: &str, s: &str| l == s || l.starts_with(&format!("{s} "));
            if !said.iter().any(|(_, e, _)| extends(e, &key)) {
                said.retain(|(_, e, _)| !extends(&key, e));
                said.push((parts, key, description));
            }
        }
        let Some((mut parts, _, desc)) = said.first().cloned() else {
            return vec![];
        };
        // The readings left are said as far as they agree; where they part, the menu tells them
        // apart.
        if let [_, others @ ..] = said.as_slice()
            && !others.is_empty()
        {
            let shared = (0..parts.len())
                .take_while(|&i| {
                    (others.iter())
                        .all(|(other, _, _)| other.get(i).map(plain) == Some(plain(&parts[i])))
                })
                .count();
            if shared > 0 {
                parts.truncate(shared);
                parts.push(text_part("…".to_owned()));
            } else {
                parts.push(text_part(format!("│ +{} more", others.len())));
            }
        }
        self.fit_with_desc(parts, desc, paint)
    }

    /// The rows piped into `call`, as what comes before it says their type is.
    fn resolve_piped_rows(&self, block: &Block, ws: &StateWorkingSet, call: &Call) -> Option<Type> {
        let inner = innermost_block(block, ws, call.head.start);
        let piped = inner.pipelines.iter().find_map(|p| {
            let at = (p.elements.iter()).position(|e| e.expr.span.contains_span(call.head))?;
            nu_parser::flow::Flow::new(ws).flowing_into(&p.elements, at)
        })?;
        (!piped.own_columns().is_empty()).then_some(piped)
    }

    fn given_to_closure(&self, call: &Call, block: &Block, ws: &StateWorkingSet) -> Segments {
        let Some(shape) = self
            .resolve_piped_rows(block, ws, call)
            .and_then(|ty| self.shape(&ty, true))
        else {
            return vec![];
        };
        let mut segments = vec![
            (self.styles.types, "$in".to_owned()),
            (self.styles.text, ": ".to_owned()),
        ];
        segments.extend(shape);
        segments
    }

    fn shape(&self, ty: &Type, row: bool) -> Option<Segments> {
        let around = self.styles.text;
        let (kind, columns) = match ty {
            Type::Table(cols) if !cols.is_empty() => (if row { "record" } else { "table" }, cols),
            Type::Record(cols) if !cols.is_empty() => ("record", cols),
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

    /// What the line hands on at `search`, after a bar: the type what comes before it gives.
    fn handed_on(&self, block: &Block, ws: &StateWorkingSet, search: usize) -> Segments {
        let inner = innermost_block(block, ws, search);
        let Some(handed) = inner
            .pipelines
            .iter()
            .rev()
            .find(|p| {
                p.elements
                    .first()
                    .is_some_and(|f| f.expr.span.start <= search)
            })
            .and_then(|p| {
                let given = p
                    .elements
                    .iter()
                    .filter(|e| e.expr.span.end <= search)
                    .count();
                nu_parser::flow::Flow::new(ws).flowing_into(&p.elements, given)
            })
        else {
            return vec![];
        };
        match &handed {
            Type::Any | Type::Nothing => vec![],
            Type::Table(cols) | Type::Record(cols) if cols.is_empty() => vec![],
            ty => self.shape(ty, false).unwrap_or_default(),
        }
    }

    fn faults_in_conditions(
        &self,
        parsed: &ParsedHighlight,
        ws: &mut StateWorkingSet,
        cursor: usize,
        line_end: usize,
    ) -> Vec<(Span, String)> {
        let mut calls: Vec<Call> = Vec::new();
        parsed.block.flat_map(
            ws,
            &|expr: &Expression| match &expr.expr {
                Expr::Call(c)
                    if c.arguments.iter().any(|a| {
                        matches!(a.expr().map(|e| &e.expr), Some(Expr::RowCondition(_)))
                    }) =>
                {
                    vec![(**c).clone()]
                }
                _ => vec![],
            },
            &mut calls,
        );
        let mut faults = Vec::new();
        for call in &calls {
            let Some(arg) = call
                .arguments
                .iter()
                .filter_map(Argument::expr)
                .find(|a| matches!(a.expr, Expr::RowCondition(_)))
            else {
                continue;
            };
            let Expr::RowCondition(mut block_id) = arg.expr else {
                continue;
            };
            let rest = ws.get_span_contents(Span::new(arg.span.start, line_end));
            let mut text = rest[..condition::extent(rest)].to_vec();
            if !(arg.span.start..=arg.span.start + text.len()).contains(&cursor) {
                text.push(b' ');
            }
            if let Some(read) = (!text.is_empty()).then(|| condition::read(&text)).flatten() {
                for slip in &read.slips {
                    let span = Span::new(
                        arg.span.start + slip.span.start,
                        arg.span.start + slip.span.end,
                    );
                    faults.push((
                        span,
                        format!("`{}` is written `{}`", slip.written, slip.meant),
                    ));
                }
            }
            let Some(rows) = self.resolve_piped_rows(&parsed.block, ws, call) else {
                continue;
            };
            let first_expr = |ws: &StateWorkingSet, id| {
                ws.get_block(id)
                    .pipelines
                    .first()?
                    .elements
                    .first()
                    .map(|e| e.expr.clone())
            };
            while let Some(el) = first_expr(ws, block_id)
                && let Expr::Collect(_, inner) = el.expr
                && let Expr::Subexpression(inner_id) = inner.expr
            {
                block_id = inner_id;
            }
            if let Some(expr) = first_expr(ws, block_id) {
                check_condition_expr(
                    ws,
                    &rows.own_columns(),
                    (cursor, line_end),
                    &expr,
                    &mut faults,
                );
            }
        }
        faults
    }

    fn sign(&mut self, line: &str, pos: usize) -> Option<Sign> {
        let pos = line.floor_char_boundary(pos.min(line.len()));
        let line = self.effective_line(line, pos);
        if !self.config.errors || line.trim().is_empty() {
            return None;
        }
        let before_cursor = line.get(..pos)?;
        let parsed = self.parse_cache.parsed(&self.engine_state, line);
        if parsed.skipped_module_load {
            return None;
        }
        let (offset, typed) = (parsed.global_span_offset, before_cursor.trim_end().len());
        let mut ws = parsed.working_set(&self.engine_state);
        let clamp = |b: usize| line.floor_char_boundary(b.saturating_sub(offset).min(line.len()));
        let within_line = |s: Span| clamp(s.start)..clamp(s.end);
        let mark = |faults: Vec<(Span, String)>| -> Option<Sign> {
            let spoken = faults
                .iter()
                .find(|(s, _)| s.start <= offset + pos && offset + pos <= s.end)
                .or_else(|| faults.first())?;
            Some(Sign {
                note: spoken.1.clone(),
                span: within_line(spoken.0),
            })
        };

        let faults = self.faults_in_conditions(&parsed, &mut ws, offset + pos, offset + line.len());
        if !faults.is_empty() {
            return mark(faults);
        }
        if let Some(err) = first_error(&parsed, offset + typed, offset + pos) {
            let note = remedy(err, &ws).unwrap_or_else(|| err.headline_and_label());
            return mark(vec![(err.span(), note)]);
        }

        let (head, word) = nu_parser::flatten_block(&ws, &parsed.block)
            .into_iter()
            .find_map(|(_, shape)| {
                let FlatShape::External(head) = shape else {
                    return None;
                };
                let word = line.get(within_line(*head))?;
                let at_end = head.end == offset + pos && line[pos..].trim().is_empty();
                (!at_end && !word.is_empty()).then(|| (*head, word.to_owned()))
            })?;
        let prog_span = Span::new(head.start, head.start + word.len());
        // Programs are found on the `PATH` of this session, as the highlighter finds them.
        let resolves = self.parse_cache.external_is_resolved(
            &self.engine_state,
            &self.stack,
            line,
            offset,
            prog_span,
            self.paths(),
        );
        let lower = word.to_lowercase();
        // Only a word that names nothing, or names in capitals what is meant in small letters,
        // is a slip: what is meant is looked for only then, as it reads the `PATH`.
        if word.contains(std::path::is_separator) || (resolves && word == lower) {
            return None;
        }
        let meant = self.programs.meant(&self.engine_state, &self.stack, &word);
        if resolves && meant.as_deref() != Some(lower.as_str()) {
            return None;
        }
        let note = meant.map_or_else(
            || format!("`{word}` is no command"),
            |m| format!("`{word}` is no command: `{m}`?"),
        );
        mark(vec![(head, note)])
    }
}

#[derive(Default)]
struct Programs {
    meant: HashMap<String, Option<String>>,
}

impl Programs {
    fn meant(&mut self, engine_state: &EngineState, stack: &Stack, word: &str) -> Option<String> {
        if let Some(meant) = self.meant.get(word) {
            return meant.clone();
        }
        let on_path = stack
            .get_env_var(engine_state, "PATH")
            .and_then(|p| p.as_list().ok())
            .into_iter()
            .flatten()
            .filter_map(|d| {
                d.coerce_str()
                    .ok()
                    .and_then(|s| std::fs::read_dir(s.as_ref()).ok())
            })
            .flatten()
            .filter_map(|e| e.ok()?.file_name().into_string().ok());
        let names: Vec<String> = engine_state
            .get_decls_sorted(false)
            .into_iter()
            .map(|(n, _)| String::from_utf8_lossy(&n).into_owned())
            .filter(|n| !n.contains(' '))
            .chain(on_path)
            .collect();
        let meant = nearest(word, names.iter().map(String::as_str)).map(str::to_owned);
        self.meant.insert(word.to_owned(), meant.clone());
        meant
    }
}

fn check_condition_expr(
    ws: &mut StateWorkingSet,
    cols: &[(String, Type)],
    (cursor, line_end): (usize, usize),
    expr: &Expression,
    faults: &mut Vec<(Span, String)>,
) {
    match &expr.expr {
        Expr::UnaryNot(inner) => check_condition_expr(ws, cols, (cursor, line_end), inner, faults),
        Expr::BinaryOp(lhs, op, rhs) => match op.expr {
            Expr::Operator(Operator::Boolean(_)) => {
                check_condition_expr(ws, cols, (cursor, line_end), lhs, faults);
                check_condition_expr(ws, cols, (cursor, line_end), rhs, faults);
            }
            Expr::Operator(_) => {
                let typing = |s: Span| s.start <= cursor && cursor <= s.end;
                let Expr::FullCellPath(path) = &lhs.expr else {
                    return;
                };
                if path.tail.is_empty() || typing(lhs.span) {
                    return;
                }
                let name = path
                    .tail
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(".");
                let Some((_, col_ty)) = cols.iter().find(|(c, _)| c == &name) else {
                    faults.push((lhs.span, format!("the rows have no column `{name}`")));
                    return;
                };
                if !typing(rhs.span) && !matches!(rhs.expr, Expr::Garbage) {
                    let (mut l, mut o, mut r) = ((**lhs).clone(), (**op).clone(), (**rhs).clone());
                    l.ty = col_ty.clone();
                    if let (_, Some(err)) = math_result_type(ws, &mut l, &mut o, &mut r) {
                        faults.push((rhs.span, err.headline_and_label()));
                    }
                }
            }
            _ => {}
        },
        // A column alone is read for whether it holds something, and must be a column too. One
        // being typed at the end of the line is not finished yet.
        Expr::FullCellPath(path) if !path.tail.is_empty() => {
            if cursor == expr.span.end && cursor == line_end {
                return;
            }
            let name = (path.tail.iter())
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(".");
            if !cols.iter().any(|(c, _)| c == &name) {
                faults.push((expr.span, format!("the rows have no column `{name}`")));
            }
        }
        _ => {}
    }
}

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

fn flag_at(
    call: &Call,
    ws: &StateWorkingSet,
    sig: &nu_protocol::Signature,
    cursor: usize,
) -> Option<(Option<String>, String)> {
    let flag = call
        .arguments
        .iter()
        .find_map(|arg| match arg {
            Argument::Named((l, s, _)) if arg.span().touches(cursor) => {
                find_flag(sig, FlagRef::from_named(l, s.as_ref()))
            }
            _ => None,
        })
        .or_else(|| pending_flag_value(call, ws, cursor).and_then(|f| find_flag(sig, f)))?;
    Some((flag.arg.as_ref().and_then(shape_label), flag.desc.clone()))
}

fn fit(
    parts: Vec<Segments>,
    emphasized: Option<usize>,
    description: Option<String>,
    budget: usize,
    text: Style,
) -> Segments {
    let widths: Vec<usize> = parts
        .iter()
        .map(|cells| cells.iter().map(|(_, s)| shown_text(s).width()).sum())
        .collect();
    let mut kept = vec![true; parts.len()];
    let total = |kept: &[bool]| -> usize {
        let (mut sum, mut out) = (0, false);
        for (idx, &keep) in kept.iter().enumerate() {
            if keep {
                sum += widths[idx] + usize::from(idx > 0);
                out = false;
            } else if !out {
                sum += 2;
                out = true;
            }
        }
        sum
    };
    let description = description.filter(|d| total(&kept) + GAP.len() + d.width() <= budget);
    let focus = emphasized.unwrap_or(0);
    while total(&kept) > budget {
        let Some(farthest) = (1..parts.len())
            .filter(|&i| kept[i] && Some(i) != emphasized)
            .max_by_key(|&i| (i.abs_diff(focus), i))
        else {
            break;
        };
        kept[farthest] = false;
    }

    let (mut segments, mut out) = (Vec::new(), false);
    for (idx, part) in parts.into_iter().enumerate() {
        if kept[idx] {
            if idx > 0 {
                segments.push((text, " ".to_owned()));
            }
            segments.extend(part);
            out = false;
        } else if !out {
            segments.push((text, " …".to_owned()));
            out = true;
        }
    }
    if let Some(desc) = description {
        push_part(&mut segments, text.italic(), desc);
    }
    segments
}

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

fn push_part(segments: &mut Segments, style: Style, part: String) {
    if !segments.is_empty() {
        segments.push((style, GAP.to_string()));
    }
    segments.push((style, part));
}

fn first_error(parsed: &ParsedHighlight, typed: usize, cursor: usize) -> Option<&ParseError> {
    if is_incomplete(&parsed.errors) {
        return None;
    }
    parsed.errors.iter().find(|err| {
        let span = err.span();
        let awaits = matches!(
            err,
            ParseError::MissingPositional(..)
                | ParseError::KeywordMissingArgument(..)
                | ParseError::MissingFlagParam(..)
                | ParseError::MissingRequiredFlag(..)
                | ParseError::MissingType(..)
                | ParseError::IncompleteMathExpression(..)
                | ParseError::Expected(..)
                | ParseError::ExpectedWithStringMsg(..)
                | ParseError::ExpectedKeyword(..)
        );
        !(span.touches(cursor) || (awaits && span.start <= cursor && typed <= span.end))
    })
}

fn remedy(error: &ParseError, ws: &StateWorkingSet) -> Option<String> {
    let ParseError::UnknownFlag(command, flag, ..) = error else {
        return None;
    };
    let sig = ws.get_decl(ws.find_decl(command.as_bytes())?).signature();
    let dashed = |n: &str| {
        if n.chars().count() == 1 {
            format!("-{n}")
        } else {
            format!("--{n}")
        }
    };
    let typed = flag.trim_start_matches('-');
    let meant = nearest(typed, sig.named.iter().filter_map(|n| n.long_name()))?;
    Some(format!(
        "`{command}` has no flag `{}`: `{}`?",
        dashed(typed),
        dashed(meant)
    ))
}

/// Innermost external call containing `pos` in O(depth) via `path_at`, excluding closure params.
fn innermost_external(block: &Block, ws: &StateWorkingSet, pos: usize) -> Option<(Span, Span)> {
    let path = path_at(block, ws, pos);
    if path.iter().any(|(_, e)| in_closure_params(e, ws, pos)) {
        return None;
    }
    path.into_iter()
        .rev()
        .find_map(|(_, expr)| match &expr.expr {
            Expr::ExternalCall(head, _) if expr.span.contains(pos) => {
                let text = ws.get_span_contents(head.span);
                let name = text.strip_prefix(b"^").unwrap_or(text);
                Some((
                    expr.span,
                    Span::new(head.span.end - name.len(), head.span.end),
                ))
            }
            _ => None,
        })
}

fn innermost_block<'a>(block: &'a Block, ws: &'a StateWorkingSet, pos: usize) -> &'a Block {
    path_at(block, ws, pos)
        .into_iter()
        .rev()
        .find_map(|(_, expr)| {
            let (Expr::Block(id) | Expr::Closure(id) | Expr::Subexpression(id)) = &expr.expr else {
                return None;
            };
            if !expr.span.contains(pos) {
                return None;
            }
            let text = ws.get_span_contents(expr.span);
            let close = (text.first() == Some(&b'{'))
                .then_some(b'}')
                .or_else(|| (text.first() == Some(&b'(')).then_some(b')'));
            let on_bracket = close.is_some_and(|c| {
                pos == expr.span.start
                    || (text.len() > 1 && text.last() == Some(&c) && pos + 1 == expr.span.end)
            });
            (!on_bracket).then(|| ws.get_block(*id).as_ref())
        })
        .unwrap_or(block)
}

fn output_type<'a>(
    block: &'a Block,
    ws: &'a StateWorkingSet,
    pos: usize,
) -> Option<(Span, &'a Type)> {
    let el = innermost_block(block, ws, pos)
        .pipelines
        .iter()
        .rev()
        .find(|p| p.elements.first().is_some_and(|e| e.expr.span.start <= pos))?
        .elements
        .iter()
        .rev()
        .find(|e| e.expr.span.start <= pos)?;
    let end = el.expr.span.end;
    if end <= pos {
        let (tokens, _) = lex(
            ws.get_span_contents(Span::new(end, pos + 1)),
            end,
            &[],
            &[],
            true,
        );
        if tokens
            .iter()
            .any(|t| t.contents == TokenContents::Semicolon)
        {
            return None;
        }
    }
    (!matches!(el.expr.ty, Type::Any | Type::Nothing)).then_some((el.expr.span, &el.expr.ty))
}

/// The first sentence of `text`: up to a `. ` before a capital letter.
fn first_sentence(text: &str) -> String {
    let end = (text.match_indices(". "))
        .find(|(at, _)| text[at + 2..].starts_with(|c: char| c.is_uppercase()))
        .map_or(text.len(), |(at, _)| at);
    text[..end].to_owned()
}

/// Strip ANSI CSI/OSC escape sequences while preserving tabs and non-escape control characters.
fn strip_ansi_sgr(text: &str) -> Cow<'_, str> {
    if !text.contains('\x1b') {
        return Cow::Borrowed(text);
    }
    let (bytes, mut out, mut i) = (text.as_bytes(), String::with_capacity(text.len()), 0);
    while i < bytes.len() {
        if bytes[i] != b'\x1b' {
            let Some(ch) = text.get(i..).and_then(|s| s.chars().next()) else {
                i += 1;
                continue;
            };
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        i += 1;
        match bytes.get(i) {
            Some(b'[') => {
                i += 1 + bytes[i + 1..]
                    .iter()
                    .take_while(|&&b| (0x20u8..=0x3fu8).contains(&b))
                    .count();
                i += usize::from(bytes.get(i).is_some_and(|b| (0x40..=0x7e).contains(b)));
            }
            Some(b']') => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\x07' || bytes[i..].starts_with(b"\x1b\\") {
                        i += if bytes[i] == b'\x07' { 1 } else { 2 };
                        break;
                    }
                    i += 1;
                }
            }
            Some(_) => i += text[i..].chars().next().map_or(1, char::len_utf8),
            None => {}
        }
    }
    Cow::Owned(out)
}

/// Screen column where `slice` ends after `margin` on a terminal `width` columns wide, matching
/// Reedline's frame painter for 8-column tab stops, caret-escaped control bytes, and wide wraps.
fn visual_column(margin: &str, slice: &str, width: u16) -> usize {
    let cols = usize::from(width);
    if cols == 0 {
        return 0;
    }
    let clean_margin = strip_ansi_sgr(margin);
    let row_margin = clean_margin.rsplit(['\n', '\r']).next().unwrap_or_default();
    let clean_slice = strip_ansi_sgr(slice);

    let mut col = 0usize;
    for grapheme in row_margin
        .graphemes(true)
        .chain(clean_slice.graphemes(true))
    {
        if grapheme == "\t" {
            col = (col + (8 - (col % 8))) % cols;
        } else if grapheme.chars().all(char::is_control) {
            for ch in grapheme.chars() {
                col = (col + if (ch as u32) < 0x80 { 2 } else { 4 }) % cols;
            }
        } else {
            let w = grapheme.width();
            col = match w {
                w if w >= cols => 0,
                w if w > 1 && col + w > cols => w,
                w => (col + w) % cols,
            };
        }
    }
    col
}

fn render(
    segments: &[(Style, String)],
    lead: usize,
    columns: u16,
    use_ansi_coloring: bool,
) -> String {
    if segments.is_empty() {
        return String::new();
    }
    let segments: Vec<_> = segments.iter().map(|(s, t)| (s, shown_text(t))).collect();
    let total: usize = segments
        .iter()
        .flat_map(|(_, t)| t.graphemes(true))
        .map(UnicodeWidthStr::width)
        .sum();
    let lead = lead
        .min(usize::from(columns).saturating_sub(total))
        .max(INDENT.len());
    let limit = usize::from(columns).saturating_sub(lead);
    let budget = if total > limit {
        limit.saturating_sub(1)
    } else {
        limit
    };

    let (mut out, mut used) = (" ".repeat(lead), 0);
    for (style, text) in segments {
        let (mut piece, mut cut) = (String::new(), false);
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
        out.push_str(&if use_ansi_coloring {
            style.paint(piece).to_string()
        } else {
            piece
        });
        if cut {
            break;
        }
    }
    out
}

fn shown_text(text: &str) -> String {
    let mut one_line = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\r' => one_line.push_str("\\r"),
            '\n' => one_line.push_str("\\n"),
            '\t' => one_line.push_str("\\t"),
            '\x1b' | '\x07' => one_line.push(c),
            c if c.is_control() => one_line.extend(c.escape_unicode()),
            c => one_line.push(c),
        }
    }
    strip_ansi_unlikely(&one_line).into_owned()
}

struct ConstPreview {
    budget: Duration,
    /// The REPL's engine as the preview evaluates with it: cloned once, and handed the stop of
    /// each run.
    engine_state: Option<Arc<EngineState>>,
    slot: LatestSlot,
    /// The last parsed block asked about and its preview, compared by [`Arc::ptr_eq`]: moving
    /// the cursor on the same parse reuses it, and an edit, a clear or a paste evaluates again.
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
        ws: &StateWorkingSet,
        repl_engine_state: &EngineState,
    ) -> Option<String> {
        if let Some((last_block, preview)) = &self.last
            && Arc::ptr_eq(last_block, &parsed.block)
        {
            return preview.clone();
        }
        let can_preview = parsed.errors.is_empty() && is_previewable(&parsed.block, ws);
        if can_preview && self.slot.is_busy() {
            return None;
        }
        let preview = can_preview
            .then(|| self.evaluate(parsed, repl_engine_state))
            .flatten();
        self.last = Some((Arc::clone(&parsed.block), preview.clone()));
        preview
    }

    fn evaluate(
        &mut self,
        parsed: &ParsedHighlight,
        repl_engine_state: &EngineState,
    ) -> Option<String> {
        // A run is stopped as a completion run is: what it evaluates is interrupted once its
        // budget is spent, and what it started is ended. Nothing else holds the engine when a
        // run starts, since one starts only while the slot is idle, so it is not cloned again.
        let stop = Stop::default();
        let engine = self
            .engine_state
            .get_or_insert_with(|| Arc::new(repl_engine_state.clone()));
        host::stopped_by(Arc::make_mut(engine), &stop);
        let engine_state = Arc::clone(engine);
        let (sender, receiver) = mpsc::channel();
        let (block, delta) = (parsed.block.clone(), parsed.delta.clone());
        self.slot.submit(move || {
            let evaluated =
                catch_completion_panic(|| evaluate_const_line(&engine_state, &block, &delta));
            if let Ok(p) = evaluated {
                let _ = sender.send(p);
            }
        });
        receiver.recv_timeout(self.budget).unwrap_or_else(|_| {
            stop.stop();
            None
        })
    }
}

fn evaluate_const_line(
    engine_state: &EngineState,
    block: &Block,
    delta: &StateDelta,
) -> Option<String> {
    let mut ws = StateWorkingSet::new(engine_state);
    ws.delta = delta.clone();
    let span = block.span.unwrap_or_else(Span::unknown);
    let value = eval_const_subexpression(&ws, block, PipelineData::empty(), span)
        .and_then(|data| data.into_value(span))
        .ok()?;
    let interrupted = engine_state.signals().interrupted();
    if interrupted || matches!(value, Value::Nothing { .. } | Value::Error { .. }) {
        return None;
    }
    let mut text = shown_text(&value.to_expanded_string(", ", engine_state.get_config()));
    if let Some((end, _)) = text.grapheme_indices(true).nth(PREVIEW_GRAPHEMES) {
        text.truncate(end);
    }
    Some(text)
}

fn is_previewable(block: &Block, ws: &StateWorkingSet) -> bool {
    if block
        .pipelines
        .iter()
        .flat_map(|p| &p.elements)
        .any(|e| e.redirection.is_some())
    {
        return false;
    }
    let mut flags = Vec::new();
    block.flat_map(
        ws,
        &|expr| match &expr.expr {
            Expr::Call(call) if ws.get_decl(call.decl_id).is_const() => vec![true],
            Expr::Call(_)
            | Expr::ExternalCall(..)
            | Expr::Closure(_)
            | Expr::RowCondition(_)
            | Expr::Collect(..)
            | Expr::Overlay(_) => vec![false],
            Expr::BinaryOp(..) | Expr::UnaryNot(_) | Expr::Var(_) => vec![true],
            Expr::FullCellPath(path) if !path.tail.is_empty() => vec![true],
            _ => vec![],
        },
        &mut flags,
    );
    flags.contains(&true) && !flags.contains(&false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{
        ShellError, Signals, Signature,
        engine::{Call, Command, PromptContents, Stack},
        record,
    };
    use nu_utils::time::Instant;
    use std::{
        sync::{OnceLock, atomic::AtomicBool},
        thread,
    };

    fn base_engine() -> EngineState {
        static BASE: OnceLock<EngineState> = OnceLock::new();
        let mut engine = BASE
            .get_or_init(|| {
                let mut eng =
                    nu_command::add_shell_command_context(nu_cmd_lang::create_default_context());
                let path_env = std::env::var("PATH").unwrap_or_default();
                eng.add_env_var("PATH".into(), Value::test_string(path_env));
                if let Ok(cwd) = std::env::current_dir() {
                    eng.add_env_var("PWD".into(), Value::test_string(cwd.to_string_lossy()));
                }
                eng
            })
            .clone();
        engine.prompt_state = Arc::default();
        engine
    }

    fn status_line_with(source: &str, config: StatusLineConfig) -> NuStatusLine {
        let mut engine = base_engine();
        if !source.is_empty() {
            let mut ws = StateWorkingSet::new(&engine);
            nu_parser::parse(&mut ws, None, source.as_bytes(), false);
            assert!(ws.parse_errors.is_empty(), "{:?}", ws.parse_errors);
            engine.merge_delta(ws.render()).expect("merge");
        }
        let styles = StatusStyles::new(
            Style::new().fg(Color::DarkGray),
            Style::new().fg(Color::Red),
        );
        let (eng, stack) = (Arc::new(engine), Arc::new(Stack::new()));
        let mut sl = NuStatusLine::new(eng, stack, LineParseCache::default(), config, styles);
        sl.preview.budget = Duration::from_secs(60);
        sl
    }

    fn status_line(config: StatusLineConfig) -> NuStatusLine {
        status_line_with("", config)
    }
    fn status_no_preview() -> NuStatusLine {
        status_line(StatusLineConfig {
            preview: false,
            ..StatusLineConfig::default()
        })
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

    fn shown_at(sl: &mut NuStatusLine, line: &str, pos: usize) -> String {
        sl.segments(line, pos, Paint::default())
            .0
            .into_iter()
            .map(|(_, t)| t)
            .collect()
    }
    fn shown(sl: &mut NuStatusLine, line: &str) -> String {
        shown_at(sl, line, line.len())
    }
    fn draw_line(sl: &mut NuStatusLine, line: &str, pos: usize, cols: u16, color: bool) -> String {
        reedline::StatusLine::status(sl, line, pos, cols, color)
    }

    fn marks_of(line: &str) -> (Vec<String>, String) {
        let mut sl = status_line(only("errors"));
        match sl.sign(line, line.len()) {
            Some(s) => (vec![line[s.span].to_owned()], s.note),
            None => (Vec::new(), String::new()),
        }
    }

    fn spawn_with_stack<T: Send + 'static>(
        megabytes: usize,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        thread::Builder::new()
            .stack_size(megabytes * 1024 * 1024)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap()
    }

    #[test]
    fn signature_parameters_suppression_pipes_closures_and_fitting() {
        let mut sl = status_line(only("signature"));
        #[rustfmt::skip]
        let starts = [
            ("str substring ", "<range>"), ("str replace ", "<find: string> <replace>"),
            ("str replace a ", "<replace: string | closure>"),
            ("ls | first ", "(rows: int | filesize)"),
            ("ls | select ", "...(rest: cell-path)"), ("sort-by ", "...(comparator:"),
        ];
        for (line, start) in starts {
            let said = shown(&mut sl, line);
            assert!(
                said.starts_with(start) && !said.contains("{flags}"),
                "{line}: {said}"
            );
        }

        #[rustfmt::skip]
        let exact = [
            ("ls | select name type ", ""), ("cargo build", ""), ("sort-by", ""),
            ("ls | each {|f| $f.name | cargo", ""), ("let x = ", ""),
            ("ls --al", ""), ("ls --all", ""), ("ls | length ", ""),
            ("[[a b]; [1 2]] | ", "table<a, b>"), ("{a: 1, b: 2} | ", "record<a, b>"),
            ("[1 2] | ", "list<int>"), ("[[a b]; [1 2]] | each { ", "$in: record<a, b>"),
        ];
        for (line, want) in exact {
            assert_eq!(shown(&mut sl, line), want, "{line:?}");
        }

        assert!(shown(&mut sl, "into datetime --format ").starts_with("string   Specify"));
        let mut no_prev = status_no_preview();
        let said = shown(&mut no_prev, "[[a b]; [1 2]] | each { $in.a }");
        assert!(
            !said.contains("$in:") && !said.contains("closure"),
            "{said}"
        );
        let drawn = draw_line(&mut sl, "str replace ", 12, 30, false);
        assert!(drawn.contains("<find") && drawn.width() <= 30, "{drawn}");

        let ts = Style::new();
        let parts = || {
            ["if", "<cond>", "<then_block>", "(else <else_expression>)"]
                .map(|s| vec![(ts, s.to_owned())])
                .to_vec()
        };
        let run_fit = |emp, desc: Option<&str>, budget| -> String {
            let fitted = fit(parts(), emp, desc.map(Into::into), budget, ts);
            fitted.into_iter().map(|(_, s)| s).collect()
        };
        let wide = "if <cond> <then_block> (else <else_expression>)   Condition to check.";
        assert_eq!(run_fit(Some(1), Some("Condition to check."), 200), wide);
        assert_eq!(
            run_fit(Some(1), Some("Condition to check."), 30),
            "if <cond> <then_block> …"
        );
        assert_eq!(run_fit(Some(2), None, 20), "if … <then_block> …");
    }

    #[test]
    fn condition_faults_and_a_finished_word() {
        let r1 = "[[size name]; [1kb a]] | where";
        let (m, n) = marks_of(&format!("{r1} name = a "));
        assert!(m == ["="] && n.contains("`==`"));
        for (suffix, want) in [
            ("name == a && size > 1kb ", "&&"),
            ("size > 'big' and name == a ", "'big'"),
            ("size > 'big' and siz == 1 ", "'big'"), // spellchecker:disable-line
        ] {
            assert_eq!(marks_of(&format!("{r1} {suffix}")).0, [want]);
        }

        let mut sl_err = status_line(only("errors"));
        let typing = format!("{r1} siz"); // spellchecker:disable-line
        assert!(sl_err.sign(&typing, r1.len() + 4).is_none());

        let nope_line = "ls | where nope ";
        let (marks, note_text) = marks_of(nope_line);
        assert!(marks == ["nope"] && (note_text.contains("nope") || note_text.contains("column")));
        let mut sl_full = status_no_preview();
        let _ = sl_full.sign(nope_line, nope_line.len());
        assert!(shown(&mut status_line(only("signature")), nope_line).starts_with("<condition>"));
        let drawn = draw_line(&mut sl_full, nope_line, "ls | where no".len(), 120, false);
        assert!(drawn.contains("✗") && !drawn.contains("→"), "{drawn}");

        let pipe_after = "ls | where size > 0b | ";
        assert!(sl_full.sign(pipe_after, pipe_after.len()).is_none());
        assert_eq!(
            shown(&mut sl_full, pipe_after),
            "table<name, type, size, modified>"
        );

        let help_line = "ls | where nope -h";
        assert!(sl_full.sign(help_line, help_line.len()).is_none());
    }

    #[test]
    fn error_notes_output_types_and_const_previews() {
        let mut sl_err = status_line(only("errors"));
        let dup_col = "Record field or table column used twice: col: field redefined here";
        let err_cases = [
            ("ls --hepl ", "`ls` has no flag `--hepl`: `--help`?"),
            (r#"let x: int = "a""#, ""),
            (
                r#"let x: int = "a" "#,
                "Type mismatch: expected int, found string",
            ),
            ("str substring ", ""),
            ("if true {", ""),
            ("use ./consts.nu *; $X + 1", ""),
            (
                "str substring | str length",
                "Missing required positional argument: missing range",
            ),
            (
                "[1 2] | str downcase | ls",
                "Command does not support list<int> input",
            ),
            (
                "hide $env.bar ",
                "Not a constant: Value is not a parse-time constant",
            ),
            (
                "const y = 1.. | last 2 ",
                "Incorrect value: Range must be bounded",
            ),
            ("const c = ('a-b' | split column '-' col col) ", dup_col),
            ("$X + 1", "Variable not found"),
        ];
        for (line, expected) in err_cases {
            assert_eq!(shown(&mut sl_err, line), "", "{line:?}");
            let got = sl_err
                .sign(line, line.len())
                .map(|s| s.note)
                .unwrap_or_default();
            assert_eq!(got, expected, "{line:?}");
        }

        let mut sl_type = status_line(only("type"));
        let ls_ty = "→ table<name: string, type: string, size: filesize, modified: datetime>";
        let type_cases = [
            ("[1 2 3] | math sum ", "", "→ number"),
            ("[1 2 3] | math sum", "", ""),
            ("[1 2 3]; ", "", ""),
            ("[1 2 3] # a;b", "", "→ list<int>"),
            ("ls | ", "", ls_ty),
            ("ls | get name", "", ""),
            ("ls | update name {|r| [1 2] | math sum }", "", ""),
            ("ls | update name {|r| [1 2] | math sum ", " }", "→ number"),
            ("ls | update name {|r| [1 2] | math sum ", "", "→ number"),
            ("ls | update name {|r| [1 2] | math sum", "", ""),
            ("ls | update name {|r| [1 2] | ", "}", "→ list<int>"),
            ("([1 2] | math sum ", "| into string)", "→ number"),
            ("let x = [1 2] | math sum ", "", "→ number"),
        ];
        for (before, after, want) in type_cases {
            assert_eq!(
                shown_at(&mut sl_type, &format!("{before}{after}"), before.len()),
                want,
                "{before:?}"
            );
        }

        let mut sl_prev = status_line(only("preview"));
        let preview_cases = [
            (r#""a,b" | split row ",""#, "= [a, b]"),
            ("1 + 2", "= 3"),
            (r#""a\t\u{85}b" | str trim"#, r"= a\t\u{85}b"),
            (r#""\e]8;;http://a\u{7}" + "link""#, "= link"),
            (r#""a\u{7}b" | str trim"#, "= ab"),
            ("[1 2 3]; describe", "= nothing"),
            (r#""abc""#, ""),
            ("ls | length", ""),
        ];
        for (line, expected) in preview_cases {
            sl_prev.preview.slot.wait_idle();
            assert_eq!(shown(&mut sl_prev, line), expected, "{line:?}");
        }
    }

    #[test]
    fn preview_budget_interrupt_panic_nesting_and_truncation() {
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
                _: &Call,
                _: PipelineData,
            ) -> Result<PipelineData, ShellError> {
                panic!("bug")
            }
            fn run_const(
                &self,
                _: &StateWorkingSet,
                _: &mut Stack,
                _: &Call,
                _: PipelineData,
            ) -> Result<PipelineData, ShellError> {
                panic!("bug")
            }
        }

        let mut sl_def = status_line(StatusLineConfig::default());
        assert!(shown_at(&mut sl_def, "é", 1).is_empty());
        assert!(shown_at(&mut sl_def, "ls", 3).is_empty());
        assert_eq!(
            shown(&mut status_line(only("none")), "[1 2 3] | math sum"),
            ""
        );

        let mut sl_zero = status_line(only("preview"));
        sl_zero.preview.budget = Duration::ZERO;
        assert_eq!(shown(&mut sl_zero, "1..1000000 | math sum"), "");
        sl_zero.preview.slot.wait_idle();

        // Interrupted before it starts, so that nothing depends on how fast it would be.
        let mut eng_int = base_engine();
        eng_int.set_signals(Signals::new(Arc::new(AtomicBool::new(true))));
        let parsed = LineParseCache::default().parsed(&eng_int, "1..100000000000 | math abs");
        assert_eq!(
            evaluate_const_line(&eng_int, &parsed.block, &parsed.delta),
            None
        );
        // A constant is evaluated as it is parsed, and that is interrupted as well.
        let parsed =
            LineParseCache::default().parsed(&eng_int, "const xs = 1..100000000000 | math abs");
        assert!(
            parsed
                .errors
                .iter()
                .any(|e| e.to_string().contains("interrupted"))
        );

        let mut sl_panic = status_line(only("preview"));
        let mut eng_p = (*sl_panic.engine_state).clone();
        let mut ws = StateWorkingSet::new(&eng_p);
        ws.add_decl(Box::new(Panics));
        eng_p.merge_delta(ws.render()).unwrap();
        sl_panic.engine_state = Arc::new(eng_p);
        assert_eq!(shown(&mut sl_panic, "panics"), "");
        sl_panic.preview.slot.wait_idle();
        assert_eq!(shown(&mut sl_panic, "1 + 2"), "= 3");

        let mut sl_busy = status_line(only("preview"));
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release, wait) = mpsc::channel::<()>();
        sl_busy.preview.slot.submit(move || {
            let _ = started_tx.send(());
            let _ = wait.recv();
        });
        started_rx.recv().unwrap();
        assert_eq!(shown(&mut sl_busy, "1 + 2"), "");
        drop(release);
        sl_busy.preview.slot.wait_idle();
        assert_eq!(shown(&mut sl_busy, "1 + 2"), "= 3");

        let long_prev = shown(&mut status_line(only("preview")), "1..20000 | math abs");
        assert_eq!(
            long_prev.graphemes(true).count(),
            "= ".len() + PREVIEW_GRAPHEMES
        );

        let nested = format!("{}1 + 1{}", "(".repeat(64), ")".repeat(64));
        let run_nested = move || shown(&mut status_line(only("preview")), &nested);
        assert_eq!(spawn_with_stack(8, run_nested), "= 2");

        let deep = format!(
            "{}ls | length{}",
            "ls | each {|x| (".repeat(40),
            ") }".repeat(40)
        );
        let started = Instant::now();
        spawn_with_stack(32, move || {
            let mut sl = status_line(StatusLineConfig::default());
            for pos in (0..=deep.len()).filter(|&p| deep.is_char_boundary(p)) {
                let _ = shown_at(&mut sl, &deep, pos);
            }
        });
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// What the status line shows, with the parts that may come next marked `«…»`.
    fn marked(sl: &mut NuStatusLine, line: &str) -> String {
        let active = sl.styles.active;
        let segments = sl.segments(line, line.len(), Paint::default()).0;
        let mark = |(style, text): (Style, String)| {
            if style == active {
                format!("«{text}»")
            } else {
                text
            }
        };
        segments.into_iter().map(mark).collect()
    }

    /// The status line says what the menu does not: where an option stands among the positionals
    /// still to come, which part of a word may come next, and, past a few choices, only the slot
    /// they are for.
    #[test]
    fn extern_status_says_where_the_cursor_stands() {
        let mut sl = status_line_with(
            r#"
            type rev = [rev: string]
            type revs = [(rev)? ((".." | "...") (rev)?)?]
            # Show commit logs
            extern log [revs?: revs, ...paths: path, --oneline]
            type test = ((-a | -b | -c | -d | -e))
            extern search [
                ...start: path # Starting points
                ...expr: test # Tests to apply
            ]
            "#,
            only("signature"),
        );
        for (line, want) in [
            ("log -", "«[options]» (revs) ...(paths)   Show commit logs"),
            (
                "log ma",
                "revs: [«<rev>»][(..|...)[<rev>]] ...(paths)   Show commit logs",
            ),
            (
                "log main..",
                "revs: [<rev>][(..|...)[«<rev>»]] ...(paths)   Show commit logs",
            ),
            ("search . -", "«<expr»«: »«test»«>»   Tests to apply"),
            ("search ", "«<start»«: »«path»«>»   Starting points"),
        ] {
            assert_eq!(marked(&mut sl, line), want, "{line}");
        }
    }

    const ANNOTATE_AND_ATTACH: &str = r#"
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
        extern tool [command: string, ...args: string]
        extern "tool build" []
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

    #[test]
    fn extern_readings_wrapped_delegation_alignment_styles_and_multibyte_sweep() {
        let mut sl = status_line_with(ANNOTATE_AND_ATTACH, only("signature"));
        let extra_err = "✗ `extra` is one more word than `git annotate` takes";
        #[rustfmt::skip]
        let extern_cases = [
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
            ("git annotate HEAD file extra ", extra_err),
            ("git annotate --hepl ", "✗ `--hepl` is no option of `git annotate`"),
            ("single one two ", "✗ `two` is one more word than `single` takes"),
            ("pair ", "<one: string> <two>   Take one or two"), ("tool b", "<subcommand>"),
            ("co ma", "target: <rev>[(~|^)[<int>]]…   The revision"), ("git ", "<subcommand>"),
            ("runner -exec ", "-exec: <command>   Run a command; end with `;` or `+`"),
            ("runner -exec rm ", "-exec ...(arguments)   Run a command; end with `;` or `+`"),
            ("arch ", "[options]"), ("arch -c ", "[options]   Create or extract archives"),
            ("pick ", "<mode> ...(rest)   Pick a mode"), ("verb ", "<a: string> …"),
        ];
        for (line, expected) in extern_cases {
            let said = shown(&mut sl, line);
            assert!(
                said == expected && !said.contains("external-argument"),
                "{line}: {said}"
            );
        }

        // The wrappers nu_scripts declares, which hand the rest of the line to their command.
        let mut eng = (*sl.engine_state).clone();
        let mut ws = nu_protocol::engine::StateWorkingSet::new(&eng);
        let wrappers = include_bytes!("../../../tests/fixtures/wrappers.nu");
        nu_parser::parse(&mut ws, None, wrappers, false);
        let delta = ws.render();
        eng.merge_delta(delta).expect("the wrappers merge");
        sl.engine_state = Arc::new(eng);
        for (cmd, want) in [
            (
                "sudo git annotate HEAD~1 ",
                "<file: path>   The file to annotate",
            ),
            (
                "sudo FOO=1 git annotate HEAD~1 ",
                "<file: path>   The file to annotate",
            ),
            (
                "env FOO=1 tmux attach-session -t ",
                "-t <target-session>   Session to attach to",
            ),
        ] {
            assert_eq!(shown(&mut sl, cmd), want);
        }

        for (part, line, anchor) in [
            ("signature", "ls | first ", 11),
            ("signature", "ls | first 3", 11),
            ("type", "ls | length ", 5),
            ("preview", "1 + 2", 0),
        ] {
            let (segs, at) = status_line(only(part)).segments(line, line.len(), Paint::default());
            assert!(!segs.is_empty() && at == anchor);
        }

        let mut sl_align = status_no_preview();
        sl_align
            .engine_state
            .prompt_state
            .set_contents(PromptContents {
                left: Some("\x1b[32m~/work\x1b[0m\n".into()),
                indicator: Some("❯ ".into()),
                multiline: Some("::: ".into()),
                ..Default::default()
            });
        let line = "ls | each { try { cd $in.name | cargo clean } }";
        let cols = "<name, type, size, modified>";
        let pad = |n, s: &str| format!("{}{s}", " ".repeat(n));
        let draw = |sl: &mut _, l, p| draw_line(sl, l, p, 120, false);
        assert_eq!(
            draw(&mut sl_align, line, 5),
            pad(7, &format!("table{cols}"))
        );
        assert_eq!(
            draw(&mut sl_align, line, 12),
            pad(14, &format!("$in: record{cols}"))
        );
        assert!(shown(&mut sl_align, line).is_empty());
        assert!(shown(&mut sl_align, "ls | each { try { cd $in.name | ").is_empty());
        let (p_in, inner) = (23, "ls | each { try { ls | cargo clean } }");
        assert_eq!(
            draw(&mut sl_align, inner, p_in),
            pad(2 + p_in, &format!("table{cols}"))
        );
        assert_eq!(sl_align.segments("ls|", 3, Paint::default()).1, 2);
        assert_eq!(
            sl_align.segments("ls | each {try", 14, Paint::default()).1,
            11
        );
        let ml = draw(&mut sl_align, "ls |\n  first ", 13);
        assert_eq!(
            ml.len() - ml.trim_start_matches(' ').len(),
            4 + "  first ".len()
        );
        sl_align
            .engine_state
            .prompt_state
            .set_contents(PromptContents {
                left: Some("~/long/path".into()),
                indicator: Some("\n>> ".into()),
                ..Default::default()
            });
        let nl = draw(&mut sl_align, "ls | ", 5);
        assert_eq!(nl.len() - nl.trim_start_matches(' ').len(), 3 + 5);

        #[rustfmt::skip]
        let render_cases = [
            ("abcdefghij", 0, 20, "  abcdefghij"), ("abcdefghij", 0, 12, "  abcdefghij"),
            ("abcdefghij", 0, 10, "  abcdefg…"), ("abcd", 6, 20, "      abcd"),
            ("abcd", 18, 20, "                abcd"), ("abcd", 0, 20, "  abcd"),
            ("\x1b[31mhot\x1b[0m", 0, 20, "  hot"), ("\x1b[31mhot\x1b[0m", 0, 4, "  h…"),
            ("\x1b[31mhot\x1b[0m", 0, 5, "  hot"),
            ("a\u{7f}\u{85}\tb\r\n", 0, 22, r"  a\u{7f}\u{85}\tb\r\n"),
            ("a\u{7f}\u{85}\tb\r\n", 0, 21, r"  a\u{7f}\u{85}\tb\r…"),
        ];
        for (txt, lead, cols, want) in render_cases {
            assert_eq!(
                render(&[(Style::new(), txt.to_string())], lead, cols, false),
                want
            );
        }
        let (st, lam_alef) = (Style::new().fg(Color::DarkGray), "\u{644}\u{627}");
        let hot = render(&[(st, "\x1b[31mhot\x1b[0m".into())], 0, 20, true);
        assert_eq!(hot, format!("  {}", st.paint("hot")));
        let arab = render(&[(Style::new(), lam_alef.repeat(2))], 0, 5, false);
        assert_eq!(arab, format!("  {lam_alef}…"));

        let substr_plain = "<range> ...(rest)   The range of indexes to take";
        for (part, l, plain) in [
            ("signature", "str substring ", substr_plain),
            ("preview", r#"(ansi red) + "hot""#, "= hot"),
        ] {
            let mut sl_c = status_line(only(part));
            assert_eq!(
                draw_line(&mut sl_c, l, l.len(), 140, false).trim_start(),
                plain
            );
            let col = draw_line(&mut sl_c, l, l.len(), 140, true);
            assert!(col.contains('\x1b') && strip_ansi_unlikely(&col).trim_start() == plain);
        }

        let make_styles = |entries: &[(&str, Value)]| {
            let mut e = EngineState::new();
            let color_config = entries
                .iter()
                .map(|(k, v)| ((*k).into(), v.clone()))
                .collect();
            e.set_config(Config {
                color_config,
                ..Config::default()
            });
            let stack = Stack::new();
            let comp = StyleComputer::from_config(&e, &stack);
            StatusStyles::from_config(e.get_config(), &comp)
        };
        let err_rec =
            record! { "fg" => Value::test_string("yellow"), "attr" => Value::test_string("b") };
        let custom = make_styles(&[
            ("status_line", Value::test_string("cyan")),
            ("status_line_error", Value::test_record(err_rec)),
            ("shape_type", Value::test_string("purple")),
        ]);
        let cyan = Style::new().fg(Color::Cyan);
        assert_eq!(
            (custom.text, custom.active, custom.error, custom.types),
            (
                cyan,
                cyan.bold().underline(),
                Style::new().fg(Color::Yellow).bold(),
                cyan.bold().underline().fg(Color::Purple),
            ),
        );
        let def = make_styles(&[("hints", Value::test_string("dark_gray"))]);
        assert_eq!(def.text, StatusStyles::default_text());
        assert_eq!(def.error, Style::new().fg(Color::Red));
        assert_eq!(def.types, def.active.fg(Color::LightGreen));

        let mut sl_mb = status_line_with(
            "extern デモ [名前: string, --モード(-m): string]",
            StatusLineConfig {
                preview: false,
                ..StatusLineConfig::default()
            },
        );
        assert!(shown(&mut sl_mb, "デモ ").contains("<名前: string>"));
        for b in 0..="デモ 🦀 --モード ".len() {
            let _ = draw_line(&mut sl_mb, "デモ 🦀 --モード ", b, 80, false);
        }
    }

    #[test]
    fn visual_column_handles_tabs_control_chars_ansi_sgr_and_wide_cjk_wraps() {
        // Tab advances to next 8-column stop rather than `\\t` width 2.
        assert_eq!(visual_column("> ", "a\t", 80), 8);
        assert_eq!(visual_column("\x1b[32m❯ \x1b[0m", "ab\tc", 80), 9);
        // C0 control byte renders as caret notation (`^A`, width 2) rather than `\u{1}` (width 5).
        assert_eq!(visual_column("> ", "a\x01b", 80), 6);
        // Wide CJK grapheme (width 2) at `width - 1` wraps onto col 0 of next row (`col = 2`).
        assert_eq!(visual_column("", "abcdefghiあ", 10), 2);
        assert_eq!(visual_column("", "abcdefghあ", 10), 0);
    }

    #[test]
    fn auto_pair_trailing_closers_suppress_false_errors_and_preserve_slot_signatures() {
        let mut sl = status_no_preview();

        // Empty auto-paired `()` after `where ` shows condition slot help with zero false `✗`.
        assert!(sl.sign("ls | where ()", 12).is_none());
        assert!(shown_at(&mut sl, "ls | where ()", 12).starts_with("<condition>"));

        // Typing first quoted argument in `str replace ""` shows `<find: string>` with no `✗`.
        assert!(sl.sign(r#"str replace """#, 13).is_none());
        assert!(shown_at(&mut sl, r#"str replace """#, 13).starts_with("<find: string>"));
        assert!(sl.sign(r#"str replace "foo""#, 16).is_none());
        assert!(shown_at(&mut sl, r#"str replace "foo""#, 16).starts_with("<find: string>"));

        // Incomplete math or type binding inside auto-paired `()` does not flash `✗`.
        assert!(sl.sign("let x: int = ()", 14).is_none());
        assert!(sl.sign("(1 + )", 5).is_none());

        // Real completed flag error strictly before `pos` inside parens is still reported.
        let real_err = sl
            .sign("(ls --hepl )", 11)
            .map(|s| s.note)
            .unwrap_or_default();
        assert_eq!(real_err, "`ls` has no flag `--hepl`: `--help`?");
    }

    /// A status line with `$env.PWD` set to `dir`, for previews that read the file system.
    fn status_line_in(config: StatusLineConfig, dir: &std::path::Path) -> NuStatusLine {
        let mut status_line = status_line(config);
        Arc::make_mut(&mut status_line.engine_state).add_env_var(
            "PWD".into(),
            Value::test_string(dir.to_string_lossy().into_owned()),
        );
        status_line
    }

    /// A line cleared and typed again is evaluated again: what it reads may have changed.
    #[test]
    fn preview_reevaluates_after_clear_and_reentry() {
        let dir = tempfile::TempDir::new().expect("temp dir created");
        let mut status_line = status_line_in(only("preview"), dir.path());
        let line = "'probe' | path exists";
        assert_eq!(shown(&mut status_line, line), "= false");
        status_line.preview.slot.wait_idle();
        assert_eq!(shown(&mut status_line, ""), "");
        assert!(status_line.preview.last.is_none());
        std::fs::write(dir.path().join("probe"), b"").expect("probe file created");
        assert_eq!(shown(&mut status_line, line), "= true");
    }

    /// A line parsed again after another line is evaluated again.
    #[test]
    fn preview_reevaluates_after_non_empty_reparse() {
        let dir = tempfile::TempDir::new().expect("temp dir created");
        let mut status_line = status_line_in(only("preview"), dir.path());
        let line = "'probe' | path exists";
        assert_eq!(shown(&mut status_line, line), "= false");
        status_line.preview.slot.wait_idle();
        assert_eq!(shown(&mut status_line, "1 + 2"), "= 3");
        status_line.preview.slot.wait_idle();
        std::fs::write(dir.path().join("probe"), b"").expect("probe file created");
        assert_eq!(shown(&mut status_line, line), "= true");
    }

    /// Moving the cursor on the same parse shows what was evaluated, without evaluating again.
    #[test]
    fn preview_reuses_result_across_cursor_moves_on_same_parse() {
        let dir = tempfile::TempDir::new().expect("temp dir created");
        let mut status_line = status_line_in(only("preview"), dir.path());
        let line = "'probe' | path exists";
        assert_eq!(shown_at(&mut status_line, line, line.len()), "= false");
        status_line.preview.slot.wait_idle();
        std::fs::write(dir.path().join("probe"), b"").expect("probe file created");
        assert_eq!(shown_at(&mut status_line, line, 0), "= false");
        assert_eq!(shown_at(&mut status_line, line, 8), "= false");
    }
}
