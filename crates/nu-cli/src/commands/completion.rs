//! `completion` command family: `inspect`, `why`, `preview`, `admit`,
//! `check`, and `diff` — first-class CLI tooling for Nushell's declarative completion language.

use nu_completion::{Admission, CacheEntry, Deferred, Note, Verdict, World};
use nu_engine::command_prelude::*;

use crate::completions::{
    declared::{Admissions, answer_line},
    tables::table_cache,
};

#[derive(Clone)]
pub struct CompletionCmd;

impl Command for CompletionCmd {
    fn name(&self) -> &str {
        "completion"
    }

    fn description(&self) -> &str {
        "Inspect, explain and test declarative completions, and admit remote worlds."
    }

    fn signature(&self) -> Signature {
        Signature::build("completion")
            .input_output_types(vec![(Type::Nothing, Type::String)])
            .category(Category::Core)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(Value::string(
            nu_engine::get_full_help(self, engine_state, stack, call.head),
            call.head,
        )
        .into_pipeline_data())
    }
}

#[derive(Clone)]
pub struct CompletionInspect;

impl Command for CompletionInspect {
    fn name(&self) -> &str {
        "completion inspect"
    }

    fn description(&self) -> &str {
        "Inspect the structured completion routing, sections, and offers for a command line."
    }

    fn signature(&self) -> Signature {
        line_cursor_signature(self.name(), "Command line to inspect.", Type::record())
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let (line, cursor) = line_and_cursor(engine_state, stack, call)?;
        let span = call.head;

        let Some(ans) = answer_line(engine_state, stack, &line, cursor) else {
            return Ok(Value::record(
                record! {
                    "matched" => Value::bool(false, span),
                    "world" => Value::string("local", span),
                    "offers" => Value::list(vec![], span),
                    "sections" => Value::list(vec![], span),
                    "cache" => cache_table(engine_state, span),
                },
                span,
            )
            .into_pipeline_data());
        };

        let offers: Vec<Value> = ans
            .offers()
            .map(|(_, o)| {
                Value::record(
                    record! {
                        "value" => Value::string(o.value.clone(), span),
                        "insert" => Value::string(o.insert.clone(), span),
                        "description" => o.description.as_ref().map_or_else(
                            || Value::nothing(span),
                            |d| Value::string(d.clone(), span),
                        ),
                        "start" => Value::int(o.replace.start as i64, span),
                        "end" => Value::int(o.replace.end as i64, span),
                    },
                    span,
                )
            })
            .collect();

        let sections: Vec<Value> = ans
            .sections
            .iter()
            .map(|sec| {
                let notes: Vec<Value> = sec
                    .notes
                    .iter()
                    .map(|n| Value::string(format_note(n), span))
                    .collect();
                let text = |text: Option<&String>| {
                    text.map_or_else(|| Value::nothing(span), |t| Value::string(t, span))
                };
                Value::record(
                    record! {
                        "owner" => Value::string(sec.owner.key.join(" "), span),
                        "part" => Value::string(sec.owner.part.to_string(), span),
                        "verdict" => Value::string(format_verdict(&sec.verdict), span),
                        "count" => Value::int(sec.offers.len() as i64, span),
                        "notes" => Value::list(notes, span),
                        "source" => text(sec.witness.as_ref().map(|w| &w.relation)),
                        "refresh" => text(sec.witness.as_ref().map(|w| &w.status)),
                    },
                    span,
                )
            })
            .collect();

        Ok(Value::record(
            record! {
                "matched" => Value::bool(true, span),
                "offers" => Value::list(offers, span),
                "sections" => Value::list(sections, span),
                "cache" => cache_table(engine_state, span),
            },
            span,
        )
        .into_pipeline_data())
    }
}

#[derive(Clone)]
pub struct CompletionWhy;

impl Command for CompletionWhy {
    fn name(&self) -> &str {
        "completion why"
    }

    fn description(&self) -> &str {
        "Explain why a command line produces its completions, suppressed flags, or empty verdict."
    }

    fn signature(&self) -> Signature {
        line_cursor_signature(self.name(), "Command line to explain.", Type::String)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let (line, cursor) = line_and_cursor(engine_state, stack, call)?;

        let Some(ans) = answer_line(engine_state, stack, &line, cursor) else {
            return Ok(Value::string(
                "no declared completion spec matched this command line",
                call.head,
            )
            .into_pipeline_data());
        };

        use std::fmt::Write as _;
        let mut out = String::new();
        for sec in &ans.sections {
            let _ = writeln!(
                out,
                "- {} [{}]: {} ({} offers)",
                sec.owner.key.join(" "),
                sec.owner.part,
                format_verdict(&sec.verdict),
                sec.offers.len()
            );
            for note in &sec.notes {
                let _ = writeln!(out, "  note: {}", format_note(note));
            }
            if let Some(w) = &sec.witness {
                let _ = writeln!(out, "  source: {} ({})", w.relation, w.status);
            }
        }
        Ok(Value::string(out.trim_end(), call.head).into_pipeline_data())
    }
}

#[derive(Clone)]
pub struct CompletionPreview;

impl Command for CompletionPreview {
    fn name(&self) -> &str {
        "completion preview"
    }

    fn description(&self) -> &str {
        "Preview the resulting command line after applying each completion offer."
    }

    fn signature(&self) -> Signature {
        line_cursor_signature(self.name(), "Command line to preview.", Type::table())
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let (line, cursor) = line_and_cursor(engine_state, stack, call)?;
        let span = call.head;

        let Some(ans) = answer_line(engine_state, stack, &line, cursor) else {
            return Ok(Value::list(vec![], span).into_pipeline_data());
        };

        let rows: Vec<Value> = (ans.sections.iter())
            .flat_map(|sec| sec.offers.iter().map(move |o| (sec, o)))
            .map(|(sec, o)| {
                let mut edited = line.clone();
                if o.replace.start <= o.replace.end && o.replace.end <= edited.len() {
                    edited.replace_range(o.replace.clone(), &o.insert);
                }
                let refresh = (sec.witness.as_ref())
                    .map_or_else(|| Value::nothing(span), |w| Value::string(&w.status, span));
                Value::record(
                    record! {
                        "value" => Value::string(o.value.clone(), span),
                        "line" => Value::string(edited, span),
                        "refresh" => refresh,
                    },
                    span,
                )
            })
            .collect();
        Ok(Value::list(rows, span).into_pipeline_data())
    }
}

#[derive(Clone)]
pub struct CompletionAdmit;

impl Command for CompletionAdmit {
    fn name(&self) -> &str {
        "completion admit"
    }

    fn description(&self) -> &str {
        "Map a remote destination (e.g. ssh host) to a named completion world, or deny it."
    }

    fn signature(&self) -> Signature {
        Signature::build("completion admit")
            .required(
                "destination",
                SyntaxShape::String,
                "Destination string (e.g. `prod`).",
            )
            .optional(
                "world",
                SyntaxShape::String,
                "Named world to admit (defaults to destination).",
            )
            .switch(
                "deny",
                "Explicitly deny remote completion for this destination.",
                Some('d'),
            )
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .category(Category::Core)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let dest: String = call.req(engine_state, stack, 0)?;
        let deny = call.has_flag(engine_state, stack, "deny")?;
        let admission = if deny {
            Admission::Denied
        } else {
            let world = call
                .opt::<String>(engine_state, stack, 1)?
                .unwrap_or_else(|| dest.clone());
            Admission::Known(if world == "local" {
                World::Local
            } else {
                World::Named(world)
            })
        };
        engine_state
            .completion
            .shared::<Admissions>()
            .admit(dest, admission);
        Ok(PipelineData::empty())
    }
}

#[derive(Clone)]
pub struct CompletionCheck;

impl Command for CompletionCheck {
    fn name(&self) -> &str {
        "completion check"
    }

    fn description(&self) -> &str {
        "List the externs written in the completion language, each reading lowered, and the sources completion keeps with their refresh state."
    }

    fn signature(&self) -> Signature {
        Signature::build("completion check")
            .input_output_types(vec![(Type::Nothing, Type::table())])
            .category(Category::Core)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let span = call.head;
        let mut rows = Vec::new();
        // The externs written in the completion language, each reading lowered.
        let working_set = StateWorkingSet::new(engine_state);
        let mut heads: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        working_set.traverse_commands(|name, decl_id| {
            if working_set.get_decl(decl_id).as_extern().is_some()
                && let Some(head) = std::str::from_utf8(name)
                    .ok()
                    .and_then(|s| s.split_whitespace().next())
            {
                heads.insert(head.to_owned());
            }
        });
        for head in heads {
            for (name, decl_id) in working_set.user_extern_family(head.as_bytes()) {
                let Some(decl) = working_set.get_decl(decl_id).as_extern() else {
                    continue;
                };
                let display = String::from_utf8_lossy(&name).into_owned();
                for reading in &decl.readings {
                    let summary = format!(
                        "elements={}, rules={}",
                        reading.elements.len(),
                        reading.rules.len()
                    );
                    rows.push(Value::record(
                        record! {
                            "name" => Value::string(display.clone(), span),
                            "kind" => Value::string("extern", span),
                            "summary" => Value::string(summary, span),
                        },
                        span,
                    ));
                }
            }
        }
        // What completion's sources gave, and how fresh it is.
        for entry in table_cache(engine_state).entries() {
            rows.push(Value::record(
                record! {
                    "name" => Value::string(entry.key.to_string(), span),
                    "kind" => Value::string("source", span),
                    "summary" => Value::string(summary_of(&entry), span),
                },
                span,
            ));
        }
        Ok(Value::list(rows, span).into_pipeline_data())
    }
}

fn line_cursor_signature(name: &str, line_desc: &str, output: Type) -> Signature {
    Signature::build(name)
        .required("line", SyntaxShape::String, line_desc)
        .named(
            "cursor",
            SyntaxShape::Int,
            "Byte offset of cursor (defaults to end of line).",
            Some('c'),
        )
        .input_output_types(vec![(Type::Nothing, output)])
        .category(Category::Core)
}

fn line_and_cursor(
    engine_state: &EngineState,
    stack: &mut Stack,
    call: &Call,
) -> Result<(String, usize), ShellError> {
    let line: String = call.req(engine_state, stack, 0)?;
    let cursor = call
        .get_flag::<i64>(engine_state, stack, "cursor")?
        .map_or(line.len(), |n| n.max(0) as usize);
    Ok((line, cursor))
}

/// How fresh a kept source is, how it refreshes, how old it is and what it watches.
fn summary_of(entry: &CacheEntry) -> String {
    use std::fmt::Write as _;
    let mut summary = format!("{}, refresh {}", entry.freshness, entry.refresh);
    if let Some(age) = entry.age {
        let _ = write!(summary, ", fetched {}ms ago", age.as_millis());
    }
    if !entry.watched.is_empty() {
        let watched: Vec<String> = (entry.watched.iter())
            .map(|path| path.display().to_string())
            .collect();
        let _ = write!(summary, ", watching {}", watched.join(" "));
    }
    summary
}

/// The sources completion keeps, as a table: what each is asked with, how fresh it is, how it
/// refreshes, how old it is and what it watches.
fn cache_table(engine_state: &EngineState, span: Span) -> Value {
    let rows = (table_cache(engine_state).entries().into_iter())
        .map(|entry| {
            let watched = (entry.watched.iter())
                .map(|path| Value::string(path.display().to_string(), span))
                .collect();
            Value::record(
                record! {
                    "source" => Value::string(entry.key.to_string(), span),
                    "freshness" => Value::string(entry.freshness.to_string(), span),
                    "refresh" => Value::string(entry.refresh.to_string(), span),
                    "age" => entry.age.map_or_else(
                        || Value::nothing(span),
                        |age| Value::duration(age.as_nanos().min(i64::MAX as u128) as i64, span),
                    ),
                    "watched" => Value::list(watched, span),
                },
                span,
            )
        })
        .collect();
    Value::list(rows, span)
}

fn format_verdict(verdict: &Verdict) -> String {
    match verdict {
        Verdict::Offered => "offered".into(),
        Verdict::Text => "text".into(),
        Verdict::Empty(why) => format!("empty({why})"),
        Verdict::Opaque(why) => format!("opaque({why})"),
        Verdict::Deferred(Deferred::Paths { dirs: true, .. }) => "deferred(dir)".into(),
        Verdict::Deferred(Deferred::Paths { dirs: false, .. }) => "deferred(path)".into(),
        Verdict::Deferred(Deferred::Fallback) => "deferred(fallback)".into(),
        Verdict::Deferred(Deferred::Custom(_)) => "deferred(custom)".into(),
        Verdict::Deferred(Deferred::CommandLine { from_atom, .. }) => {
            format!("deferred(command-line@{from_atom})")
        }
    }
}

fn format_note(note: &Note) -> String {
    match note {
        Note::Blocked {
            candidate,
            rule,
            other,
            label,
        } => match label {
            Some(label) => format!("blocked `{candidate}` by {label} with `{other}`"),
            None => format!("blocked `{candidate}` by {} with `{other}`", rule.name()),
        },
        Note::AlreadyGiven(opt) => format!("already given `{opt}`"),
        Note::MissingObligation(rule, group) => {
            format!("missing {} obligation: {}", rule.name(), group.join(", "))
        }
        Note::Spent { candidate } => format!("spent `{candidate}`"),
        Note::Reading { index, of } => format!("reading {index} of {of}"),
        Note::Opened(section) => format!("section `{section}` is open"),
        Note::Joined {
            source,
            column,
            filters,
            rows,
        } => {
            let filters: Vec<String> = filters.iter().map(|(k, v)| format!("{k}={v}")).collect();
            format!(
                "{source}.{column} where {} ({rows} rows)",
                filters.join(", ")
            )
        }
    }
}
