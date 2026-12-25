//! What is wrong with a line, as the status line says it.

use super::{Place, effective_line, rows_into};
use crate::{
    completions::{condition, keywords_of, rank::nearest},
    syntax_highlight::LineParseCache,
    syntax_layout::Layout,
    validation::is_incomplete,
};
use nu_parser::{
    cursor::{has_subcommands, subcommands, words},
    math_result_type,
};
use nu_protocol::{
    BlockId, IN_VARIABLE_ID, ParseError, Span, Type, VarId,
    ast::{Argument, Expr, Expression, FullCellPath, Operator, PathMember, Traverse},
    casing::Casing,
    engine::{EngineState, Stack, StateWorkingSet},
};
use std::{
    cell::OnceCell,
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

/// Something wrong with a line: what is said of it, and the text it is about.
#[derive(Clone)]
pub(crate) struct Fault {
    pub(crate) span: Span,
    pub(super) note: String,
}

/// Finds what is wrong with the line of a prompt: once, for the highlighter to mark the words at
/// fault and for the status line to say what is wrong with them.
#[derive(Clone)]
pub(crate) struct Faults(Arc<Mutex<Checked>>);

struct Checked {
    programs: Programs,
    /// What was last asked about, by its parse and the cursor, and what was wrong.
    last: Option<(Arc<Layout>, usize, Option<Fault>)>,
}

impl Faults {
    pub(crate) fn new(
        engine_state: Arc<EngineState>,
        stack: Arc<Stack>,
        cache: LineParseCache,
    ) -> Self {
        Self(Arc::new(Mutex::new(Checked {
            programs: Programs::new(engine_state, stack, cache),
            last: None,
        })))
    }

    /// What is wrong with `line`, read in `engine_state`, while the cursor is at `pos`.
    pub(crate) fn at(&self, engine_state: &EngineState, line: &str, pos: usize) -> Option<Fault> {
        let mut checked = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Checked { programs, last } = &mut *checked;
        let line = effective_line(&programs.cache, engine_state, line, pos);
        let parsed = programs.cache.parsed(engine_state, line);
        if let Some((layout, at, fault)) = last
            && Arc::ptr_eq(layout, &parsed.layout)
            && *at == pos
        {
            return fault.clone();
        }
        let fault = Place::read(engine_state, &parsed, line, pos, |place| {
            place.fault(programs)
        });
        *last = Some((parsed.layout, pos, fault.clone()));
        fault
    }
}

impl Place<'_> {
    /// The fault to say: the one the cursor is on, or else the first. What is still being typed
    /// is not a fault yet, and a line whose imports are not loaded has errors it doesn't have.
    fn fault(&self, programs: &mut Programs) -> Option<Fault> {
        if self.parsed.skipped_module_load {
            return None;
        }
        // The parser reports a slip in a condition as well, in other words.
        let conditions = self.condition_faults();
        if !conditions.is_empty() {
            return self.spoken(conditions, |fault| fault.span);
        }
        self.parse_fault()
            .or_else(|| self.stray_word())
            .or_else(|| {
                let missing = (self.parsed.layout.programs())
                    .map(|(range, name)| (self.global(range.start, range.end), name))
                    .filter(|(span, _)| !self.is_typed(*span))
                    .filter_map(|(span, name)| Some((span, programs.note(name)?)))
                    .map(|(span, note)| Fault { span, note });
                self.spoken(missing, |fault| fault.span)
            })
    }

    /// Of what was found, the one to speak of.
    fn spoken<T>(
        &self,
        found: impl IntoIterator<Item = T>,
        span_of: impl Fn(&T) -> Span,
    ) -> Option<T> {
        let mut first = None;
        for item in found {
            let span = span_of(&item);
            if self.is_typed(span) {
                continue;
            }
            if span.touches(self.cursor()) {
                return Some(item);
            }
            first.get_or_insert(item);
        }
        first
    }

    /// Whether `span` is still being typed: the cursor is at its end, or among its words.
    fn is_typed(&self, span: Span) -> bool {
        let words = || self.working_set.get_span_contents(span).trim_ascii();
        self.cursor() == span.end
            || span.touches(self.cursor()) && words().iter().any(u8::is_ascii_whitespace)
    }

    /// An error of the parser, unless the line is unfinished, as the validator judges it.
    ///
    /// One saying something is missing, found between the end of the typed text and the cursor,
    /// is about the token that comes next: `str substring ` lacks its range only until it is
    /// typed.
    fn parse_fault(&self) -> Option<Fault> {
        let errors = &self.parsed.errors;
        if is_incomplete(errors) {
            return None;
        }
        let typed = self.offset() + self.before_cursor().trim_end().len();
        let next_token = |error: &ParseError| {
            let span = error.span();
            awaits_input(error) && span.start <= self.cursor() && typed <= span.end
        };
        let finished = (errors.iter()).filter(|error| !next_token(error) && !self.is_named(error));
        let error = self.spoken(finished, |error| error.span())?;
        if let Some(fault) = self.word_slip(error) {
            return self.spoken([fault], |fault| fault.span);
        }
        Some(Fault {
            span: error.span(),
            note: remedy(error, self.working_set).unwrap_or_else(|| error.headline_and_label()),
        })
    }

    /// Whether `error` is about what is piped into a command whose name the cursor is still in:
    /// `into` takes nothing, and `into int`, of which `into in` is typed, does.
    fn is_named(&self, error: &ParseError) -> bool {
        let ParseError::InputMismatch(_, head) = error else {
            return false;
        };
        let Some(next) = (head.end <= self.cursor()).then(|| {
            self.working_set
                .get_span_contents(Span::new(head.end, self.cursor()))
        }) else {
            return false;
        };
        !next.trim_ascii_start().iter().any(u8::is_ascii_whitespace)
            && has_subcommands(self.working_set, self.working_set.get_span_contents(*head))
    }

    /// The word that is why a command failed to parse with `error`: one that is no subcommand of a
    /// command that has no other use for a word, or one misspelling a keyword. The parser reads
    /// `els` as a part of the condition, and says so of what comes before it.
    fn word_slip(&self, error: &ParseError) -> Option<Fault> {
        let (ws, failed) = (self.working_set, error.span());
        let mut calls = Vec::new();
        self.parsed.block.flat_map(
            ws,
            &|expr| match &expr.expr {
                Expr::Call(call) if expr.span.contains_span(failed) => vec![(expr.span, call)],
                _ => vec![],
            },
            &mut calls,
        );
        let (span, call) = calls.into_iter().min_by_key(|(span, _)| span.len())?;
        if let ParseError::ExtraPositional(..) = error
            && let between = Span::new(call.head.end, failed.start.max(call.head.end))
            && ws.get_span_contents(between).trim_ascii().is_empty()
        {
            let known = subcommands(ws, ws.get_span_contents(call.head));
            let word = String::from_utf8_lossy(ws.get_span_contents(failed));
            let command = String::from_utf8_lossy(ws.get_span_contents(call.head));
            let meant = nearest(&word, known.iter().map(String::as_str));
            let meant = meant.map_or(String::new(), |meant| format!(": `{meant}`?"));
            return (!known.is_empty()).then(|| Fault {
                span: failed,
                note: format!("`{word}` is no subcommand of `{command}`{meant}"),
            });
        }
        let signature = ws.get_decl_signature_shared(call.decl_id);
        let mut keywords = Vec::new();
        for arg in (signature.required_positional.iter()).chain(&signature.optional_positional) {
            keywords_of(&arg.shape, &mut keywords);
        }
        let keywords = (keywords.iter()).filter_map(|word| std::str::from_utf8(word).ok());
        let after = Span::new(call.head.end, span.end.max(call.head.end));
        (words(ws.get_span_contents(after)).into_iter()).find_map(|(range, word)| {
            let word = std::str::from_utf8(word).ok()?;
            let meant = nearest(word, keywords.clone())?;
            Some(Fault {
                span: Span::new(after.start + range.start, after.start + range.end),
                note: format!("`{word}` is no keyword of `{}`: `{meant}`?", signature.name),
            })
        })
    }

    /// A word that the declaration of the external has no place for, and that misspells one it
    /// has. Any other may be right: the program knows more than is declared of it, and what is
    /// declared to be all there is the parser checks.
    fn stray_word(&self) -> Option<Fault> {
        let help = self.extern_help.as_ref()?;
        let stray = help
            .stray
            .as_ref()
            .filter(|stray| !stray.written.is_empty())?;
        let word = match stray.option {
            true => stray.word.split('=').next()?,
            false => &stray.word,
        };
        let meant = nearest(word, stray.known.iter().map(String::as_str))?;
        let kind = if stray.option { "option" } else { "subcommand" };
        let route = help.route.join(" ");
        let fault = Fault {
            span: self.global(stray.written.start, stray.written.end),
            note: format!("`{word}` is no {kind} of `{route}`: `{meant}`?"),
        };
        self.spoken([fault], |fault| fault.span)
    }

    /// The faults of the row conditions of the line: an operator of another language, a column
    /// the rows piped in don't have, and a value the column can't be compared with.
    fn condition_faults(&self) -> Vec<Fault> {
        let ws = self.working_set;
        let mut conditions = Vec::new();
        self.parsed.block.flat_map(
            ws,
            &|expr: &Expression| {
                let Expr::Call(call) = &expr.expr else {
                    return vec![];
                };
                let condition = call.arguments.iter().filter_map(Argument::expr);
                condition
                    .filter_map(|arg| match arg.expr {
                        Expr::RowCondition(block_id) => {
                            Some((call.head.start, arg.span.start, block_id))
                        }
                        _ => None,
                    })
                    .collect()
            },
            &mut conditions,
        );

        let mut faults = Vec::new();
        for (head, start, block_id) in conditions {
            // A condition that an alias brings is not on the line.
            let Some(rest) = (start.checked_sub(self.offset()))
                .and_then(|from| self.line.as_bytes().get(from..))
            else {
                continue;
            };
            let mut text = rest[..condition::extent(rest)].to_vec();
            // As if a word followed: the last one is read too, and is dropped while it is typed.
            text.push(b' ');
            let slips = condition::read(&text).map_or(vec![], |read| read.slips);
            faults.extend(slips.into_iter().map(|slip| Fault {
                span: Span::new(start + slip.span.start, start + slip.span.end),
                note: format!("`{}` is written `{}`", slip.written, slip.meant),
            }));
            if let Some(rows) = rows_into(&self.parsed.block, ws, head) {
                let mut row = Row {
                    ty: Type::Record(rows.own_columns().into()),
                    named: vec![IN_VARIABLE_ID],
                };
                if let Some(condition) = row.condition(ws, block_id) {
                    self.check_condition(&row, condition, &mut faults);
                }
            }
        }
        faults
    }

    fn check_condition(&self, row: &Row, expr: &Expression, faults: &mut Vec<Fault>) {
        match &expr.expr {
            Expr::UnaryNot(inner) => self.check_condition(row, inner, faults),
            Expr::BinaryOp(lhs, op, rhs) => match (&op.expr, &lhs.expr) {
                (Expr::Operator(Operator::Boolean(_)), _) => {
                    self.check_condition(row, lhs, faults);
                    self.check_condition(row, rhs, faults);
                }
                (Expr::Operator(_), Expr::FullCellPath(path)) if !path.tail.is_empty() => {
                    match row.column(path) {
                        Column::Missing(name) => faults.push(no_column(lhs.span, &name)),
                        Column::Unknown => {}
                        Column::Of(_) if matches!(rhs.expr, Expr::Garbage) => {}
                        Column::Of(ty) => {
                            let mut lhs = lhs.as_ref().clone();
                            lhs.ty = ty;
                            let (mut op, mut rhs) = (op.as_ref().clone(), rhs.as_ref().clone());
                            let mut scratch = self.parsed.working_set(self.engine_state);
                            let (_, error) =
                                math_result_type(&mut scratch, &mut lhs, &mut op, &mut rhs);
                            faults.extend(error.map(|error| Fault {
                                span: rhs.span,
                                note: error.headline_and_label(),
                            }));
                        }
                    }
                }
                _ => {}
            },
            // A column alone is read for whether it holds something, and must be a column too.
            Expr::FullCellPath(path) if !path.tail.is_empty() => {
                if let Column::Missing(name) = row.column(path) {
                    faults.push(no_column(expr.span, &name));
                }
            }
            _ => {}
        }
    }
}

/// A row that a condition is about.
struct Row {
    ty: Type,
    /// The variables it goes by in the condition.
    named: Vec<VarId>,
}

/// What a cell path of a condition names in a row.
enum Column {
    Of(Type),
    /// The row has columns, and not this one.
    Missing(String),
    /// Nothing known: it is of something else, may be missing, or is in a value of any type.
    Unknown,
}

impl Row {
    /// What the condition `block_id` computes, out of the `$in` it may be collected from.
    fn condition<'a>(
        &mut self,
        working_set: &'a StateWorkingSet,
        block_id: BlockId,
    ) -> Option<&'a Expression> {
        let block = working_set.get_block(block_id);
        let parameters = block.signature.required_positional.iter();
        self.named.extend(parameters.filter_map(|arg| arg.var_id));
        let expr = &block.pipelines.first()?.elements.first()?.expr;
        if let Expr::Collect(var_id, inner) = &expr.expr
            && let Expr::Subexpression(inner_id) = inner.expr
        {
            self.named.push(*var_id);
            return self.condition(working_set, inner_id);
        }
        Some(expr)
    }

    fn column(&self, path: &FullCellPath) -> Column {
        if !matches!(path.head.expr, Expr::Var(var_id) if self.named.contains(&var_id)) {
            return Column::Unknown;
        }
        let (mut ty, mut name) = (&self.ty, String::new());
        for member in &path.tail {
            let (
                PathMember::String {
                    val,
                    optional: false,
                    casing: Casing::Sensitive,
                    ..
                },
                Type::Record(columns),
            ) = (member, ty)
            else {
                return Column::Unknown;
            };
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(val);
            match columns.iter().find(|(column, _)| column == val) {
                Some((_, found)) => ty = found,
                None => return Column::Missing(name),
            }
        }
        Column::Of(ty.clone())
    }
}

fn no_column(span: Span, name: &str) -> Fault {
    Fault {
        span,
        note: format!("the rows have no column `{name}`"),
    }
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

/// What to write instead, for an error that is a slip of the fingers.
fn remedy(error: &ParseError, working_set: &StateWorkingSet) -> Option<String> {
    let ParseError::UnknownFlag(command, flag, ..) = error else {
        return None;
    };
    let decl = working_set.find_decl(command.as_bytes())?;
    let signature = working_set.get_decl(decl).signature();
    let typed = flag.trim_start_matches('-');
    let long = signature.named.iter().filter_map(|flag| flag.long_name());
    let meant = nearest(typed, long)?;
    let dashes = if typed.chars().count() == 1 {
        "-"
    } else {
        "--"
    };
    Some(format!(
        "`{command}` has no flag `{dashes}{typed}`: `--{meant}`?"
    ))
}

/// The programs of the session, as the highlighter finds them, and what was meant by a word that
/// names none.
struct Programs {
    engine_state: Arc<EngineState>,
    stack: Arc<Stack>,
    cache: LineParseCache,
    /// The commands and the files on the `PATH`, read once a prompt and only for a word that
    /// names nothing.
    names: OnceCell<Vec<String>>,
    meant: HashMap<String, Option<String>>,
}

impl Programs {
    fn new(engine_state: Arc<EngineState>, stack: Arc<Stack>, cache: LineParseCache) -> Self {
        Self {
            engine_state,
            stack,
            cache,
            names: OnceCell::new(),
            meant: HashMap::new(),
        }
    }

    /// What is wrong with running `name`: that it names nothing, or, where the file system
    /// ignores case, that it names in capitals what is meant in small letters. Only plain names
    /// are judged, as a path is one's own to write.
    fn note(&mut self, name: &str) -> Option<String> {
        let name = name.trim_start_matches('^');
        let plain = |c: char| c.is_alphanumeric() || "-_.+@".contains(c);
        if !name.starts_with(char::is_alphanumeric) || !name.chars().all(plain) {
            return None;
        }
        let resolves = (self.cache).resolves(&self.engine_state, &self.stack, name);
        let small = name.to_lowercase();
        if resolves && name == small {
            return None;
        }
        match self.meant(name) {
            Some(meant) if !resolves || meant == small => {
                Some(format!("`{name}` is no command: `{meant}`?"))
            }
            None if !resolves => Some(format!("`{name}` is no command")),
            _ => None,
        }
    }

    fn meant(&mut self, name: &str) -> Option<&str> {
        if !self.meant.contains_key(name) {
            let names = self.names.get_or_init(|| {
                let path = self.cache.path(&self.engine_state, &self.stack);
                let on_path = std::env::split_paths(path.unwrap_or_default())
                    .filter_map(|dir| std::fs::read_dir(dir).ok())
                    .flatten()
                    .filter_map(|entry| entry.ok()?.file_name().into_string().ok());
                let commands = self.engine_state.get_decls_sorted(false).into_iter();
                commands
                    .filter_map(|(name, _)| String::from_utf8(name).ok())
                    .filter(|name| !name.contains(' '))
                    .chain(on_path)
                    .collect()
            });
            let meant = nearest(name, names.iter().map(String::as_str)).map(str::to_owned);
            self.meant.insert(name.to_owned(), meant);
        }
        self.meant.get(name)?.as_deref()
    }
}
