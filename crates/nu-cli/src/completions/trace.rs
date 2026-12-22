//! A record of how one completion was answered, which `debug complete` reports.
//!
//! A [`Trace`] rides on the engine and, through [`Context::trace`], reaches every source. Only
//! a completion that is being traced has one; any other holds `None`, so each hook is a branch
//! that is skipped and allocates nothing.

use super::{
    Context, DeclaredInputs,
    base::span_record,
    completer::{CompletionSite, SiteKind},
    custom_completions::completer_input,
    to_reedline_span,
};
use nu_parser::flow::input_record;
use nu_protocol::{
    CommandWideCompleter, Completion, Record, ShellError, Span, Value,
    ast::{Expr, Slot},
    engine::StateWorkingSet,
    record,
};
use std::{cell::RefCell, rc::Rc, time::Duration};

const DROPPED_SAMPLE: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Primary,
    Fallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Answered,
    Declined,
    Skipped,
    NeedsTerminal,
    Ran,
    Refused,
}

impl Outcome {
    fn name(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::Declined => "declined",
            Self::Skipped => "skipped",
            Self::NeedsTerminal => "needs_terminal",
            Self::Ran => "ran",
            Self::Refused => "refused",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Lookup {
    Hit,
    Miss,
}

#[derive(Debug, Clone)]
pub(crate) struct Fault {
    pub(crate) at: Option<usize>,
    pub(crate) reason: String,
}

struct Step {
    reading: usize,
    name: String,
    role: Role,
    outcome: Outcome,
    failed: Option<ShellError>,
    note: Option<String>,
    candidates: usize,
    kept: usize,
    cached: Option<Lookup>,
    duration: Duration,
    handed: Option<DeclaredInputs>,
    raw: Option<Value>,
    faults: Vec<Fault>,
}

struct Dropped {
    source: String,
    text: String,
    reason: String,
}

struct Reading {
    target: reedline::Span,
    site: Value,
    inputs: Value,
}

#[derive(Default)]
struct Log {
    readings: Vec<Reading>,
    steps: Vec<Step>,
    open: Vec<usize>,
    dropped: Vec<Dropped>,
    dropped_total: usize,
}

impl Log {
    fn current(&mut self) -> Option<&mut Step> {
        self.steps.get_mut(*self.open.last()?)
    }
}

/// What was found out while one line was completed. Clones share the log.
#[derive(Clone, Default)]
pub(crate) struct Trace(Rc<RefCell<Log>>);

impl Trace {
    /// Forget what was recorded: a line that is answered again, once more sources have run, is
    /// recorded as it was answered last.
    pub(crate) fn restart(&self) {
        *self.0.borrow_mut() = Log::default();
    }

    pub(crate) fn reading(&self, site: &CompletionSite, ctx: &Context) {
        self.0.borrow_mut().readings.push(Reading {
            target: to_reedline_span(site.span, ctx.offset),
            site: site_value(site, ctx),
            inputs: completer_input(ctx, DeclaredInputs::all()),
        });
    }

    pub(crate) fn open(&self, name: &str, role: Role) {
        let mut log = self.0.borrow_mut();
        let step = Step::new(log.readings.len().saturating_sub(1), name, role);
        let at = log.steps.len();
        log.open.push(at);
        log.steps.push(step);
    }

    pub(crate) fn close(&self, outcome: Outcome, candidates: usize, kept: usize, took: Duration) {
        let mut log = self.0.borrow_mut();
        if let Some(step) = log.current() {
            step.outcome = outcome;
            step.candidates = candidates;
            step.kept = kept;
            step.duration = took;
        }
        log.open.pop();
    }

    pub(crate) fn skipped(&self, name: &str, role: Role) {
        let mut log = self.0.borrow_mut();
        let mut step = Step::new(log.readings.len().saturating_sub(1), name, role);
        step.outcome = Outcome::Skipped;
        log.steps.push(step);
    }

    fn with_current(&self, f: impl FnOnce(&mut Step)) {
        if let Some(step) = self.0.borrow_mut().current() {
            f(step);
        }
    }

    pub(crate) fn cached(&self, lookup: Lookup) {
        self.with_current(|step| step.cached = step.cached.max(Some(lookup)));
    }

    pub(crate) fn handed(&self, wanted: DeclaredInputs) {
        self.with_current(|step| step.handed = Some(wanted));
    }

    pub(crate) fn raw(&self, value: Value) {
        self.with_current(|step| step.raw = Some(value));
    }

    pub(crate) fn faults(&self, faults: Vec<Fault>) {
        self.with_current(|step| step.faults = faults);
    }

    pub(crate) fn note(&self, reason: impl Into<String>) {
        self.with_current(|step| step.note = Some(reason.into()));
    }

    pub(crate) fn fail(&self, error: ShellError) {
        self.with_current(|step| step.failed = Some(error));
    }

    pub(crate) fn dropped(&self, source: Option<&str>, text: String, reason: impl Into<String>) {
        let mut log = self.0.borrow_mut();
        log.dropped_total += 1;
        if log.dropped.len() < DROPPED_SAMPLE {
            let source = source
                .map(str::to_owned)
                .or_else(|| log.current().map(|step| step.name.clone()))
                .unwrap_or_default();
            log.dropped.push(Dropped {
                source,
                text,
                reason: reason.into(),
            });
        }
    }

    pub(crate) fn finish(&self, span: Span) -> Record {
        let log = self.0.borrow();
        let mut readings = log.readings.iter().enumerate();
        let first = readings.next().map(|(_, first)| first);
        let nothing = || Value::nothing(span);

        let other_sites = readings
            .map(|(index, r)| {
                Value::record(
                    record! {
                        "reading" => Value::int(index as i64, span),
                        "target" => span_record(r.target, span),
                        "site" => r.site.clone(),
                        "inputs" => r.inputs.clone(),
                    },
                    span,
                )
            })
            .collect();
        let dropped = log
            .dropped
            .iter()
            .map(|d| {
                Value::record(
                    record! {
                        "source" => Value::string(&d.source, span),
                        "text" => Value::string(&d.text, span),
                        "reason" => Value::string(&d.reason, span),
                    },
                    span,
                )
            })
            .collect();

        record! {
            "target" => first.map_or_else(nothing, |r| span_record(r.target, span)),
            "site" => first.map_or_else(nothing, |r| r.site.clone()),
            "inputs" => first.map_or_else(nothing, |r| r.inputs.clone()),
            "other_sites" => Value::list(other_sites, span),
            "sources" => Value::list(log.steps.iter().map(|s| s.value(span)).collect(), span),
            "dropped" => Value::list(dropped, span),
            "dropped_total" => Value::int(log.dropped_total as i64, span),
        }
    }
}

impl Step {
    fn new(reading: usize, name: &str, role: Role) -> Self {
        Self {
            reading,
            name: if name.is_empty() { "nothing" } else { name }.to_owned(),
            role,
            outcome: Outcome::Declined,
            failed: None,
            note: None,
            candidates: 0,
            kept: 0,
            cached: None,
            duration: Duration::ZERO,
            handed: None,
            raw: None,
            faults: Vec::new(),
        }
    }

    fn value(&self, span: Span) -> Value {
        let nothing = || Value::nothing(span);
        let custom = self.raw.is_some() || self.handed.is_some();
        let (outcome, error) = match (&self.failed, &self.note) {
            (Some(err), _) => ("failed", Value::error(err.clone(), span)),
            (None, Some(note)) => (self.outcome.name(), Value::string(note, span)),
            (None, None) => (self.outcome.name(), nothing()),
        };
        let handed = self.handed.filter(|_| custom).map(|w| {
            let names = [("token", w.token), ("place", w.place), ("buffer", w.buffer)];
            Value::list(
                names
                    .into_iter()
                    .filter(|(_, d)| *d)
                    .map(|(n, _)| Value::string(n, span))
                    .collect(),
                span,
            )
        });
        let faults = custom.then(|| {
            Value::list(
                self.faults
                    .iter()
                    .map(|f| {
                        Value::record(
                            record! {
                                "at" => f.at.map_or_else(nothing, |at| Value::int(at as i64, span)),
                                "reason" => Value::string(&f.reason, span),
                            },
                            span,
                        )
                    })
                    .collect(),
                span,
            )
        });

        Value::record(
            record! {
                "reading" => Value::int(self.reading as i64, span),
                "name" => Value::string(&self.name, span),
                "role" => Value::string(match self.role { Role::Primary => "primary", Role::Fallback => "fallback" }, span),
                "outcome" => Value::string(outcome, span),
                "error" => error,
                "candidates" => Value::int(self.candidates as i64, span),
                "kept" => Value::int(self.kept as i64, span),
                "cached" => Value::string(match self.cached {
                    Some(Lookup::Hit) => "hit",
                    Some(Lookup::Miss) => "miss",
                    None => "none",
                }, span),
                "duration" => Value::duration(i64::try_from(self.duration.as_nanos()).unwrap_or(i64::MAX), span),
                "handed" => handed.unwrap_or_else(nothing),
                "raw" => self.raw.clone().unwrap_or_else(nothing),
                "faults" => faults.unwrap_or_else(nothing),
            },
            span,
        )
    }
}

fn completer_value(completion: &Completion, working_set: &StateWorkingSet, span: Span) -> Value {
    match completion {
        Completion::Command(id) if id.get() < working_set.num_decls() => {
            Value::string(working_set.get_decl(*id).name(), span)
        }
        Completion::Command(_) => Value::nothing(span),
        other => other.to_value(working_set.permanent_state, span),
    }
}

fn site_value(site: &CompletionSite, ctx: &Context) -> Value {
    let (span, working_set) = (ctx.span, ctx.working_set);
    let nothing = || Value::nothing(span);
    let text = |s: &str| Value::string(s, span);
    let argument = |name: Option<&str>,
                    index: Option<usize>,
                    flag: Option<&str>,
                    shape: Option<String>,
                    completion: Option<&Completion>| {
        Value::record(
            record! {
                "name" => name.map_or_else(nothing, text),
                "index" => index.map_or_else(nothing, |i| Value::int(i as i64, span)),
                "flag" => flag.map_or_else(nothing, text),
                "shape" => shape.map_or_else(nothing, |s| Value::string(s, span)),
                "completer" => completion.map_or_else(nothing, |c| completer_value(c, working_set, span)),
            },
            span,
        )
    };

    let (command, parameter) = match (&site.kind, site.kind.call_site()) {
        (SiteKind::ExternalArg { call, index }, _) => {
            let head = match &call.expr {
                Expr::ExternalCall(head, _) => working_set.get_span_contents(head.span),
                _ => &[],
            };
            let has_ext = ctx
                .stack
                .get_config(working_set.permanent_state)
                .completions
                .external
                .completer
                .is_some();
            (
                Value::record(
                    record! {
                        "name" => text(&String::from_utf8_lossy(head)),
                        "kind" => text("external"),
                        "completer" => if has_ext { text("external completer") } else { nothing() },
                    },
                    span,
                ),
                argument(None, Some(*index), None, None, None),
            )
        }
        (kind, Some(call_site)) => {
            let decl = working_set.get_decl(call_site.call.decl_id);
            let sig = decl.signature();
            let cmd_completer = match &sig.complete {
                Some(CommandWideCompleter::Command(id)) => {
                    completer_value(&Completion::Command(*id), working_set, span)
                }
                Some(CommandWideCompleter::External) => text("external completer"),
                None => nothing(),
            };
            let command = Value::record(
                record! {
                    "name" => text(decl.name()),
                    "kind" => text(&decl.command_type().to_string()),
                    "completer" => cmd_completer,
                },
                span,
            );
            let parameter = match kind {
                SiteKind::Call {
                    slot: Slot::Positional(index),
                    ..
                } => {
                    let pos = sig.get_positional(*index);
                    argument(
                        pos.map(|p| p.name.as_str()),
                        Some(*index),
                        None,
                        pos.map(|p| p.shape.to_string()),
                        pos.and_then(|p| p.completion.as_ref()),
                    )
                }
                SiteKind::Call {
                    slot: Slot::FlagValue(flag),
                    ..
                } => {
                    let declared = nu_parser::cursor::find_flag(&sig, *flag);
                    argument(
                        None,
                        None,
                        Some(flag.name()),
                        declared
                            .as_ref()
                            .and_then(|d| d.arg.as_ref())
                            .map(ToString::to_string),
                        declared.as_ref().and_then(|d| d.completion.as_ref()),
                    )
                }
                _ => nothing(),
            };
            (command, parameter)
        }
        _ => (nothing(), nothing()),
    };

    Value::record(
        record! {
            "kind" => text(site.kind.resolved().kind()),
            "command" => command,
            "parameter" => parameter,
            "input" => input_record(ctx.piped(), span),
        },
        span,
    )
}
