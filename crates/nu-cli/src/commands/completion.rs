//! `completion` command family: `inspect`, `why`, `preview`, `relation set|list`, `admit`,
//! `check`, and `diff` — first-class CLI tooling for Nushell's declarative completion language.

use nu_completion::{Admission, Deferred, Note, Verdict};
use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;

use crate::completions::declared::{
    answer_line, parse_world, publish_relation, relation_from_value,
};

#[derive(Clone)]
pub struct CompletionCmd;

impl Command for CompletionCmd {
    fn name(&self) -> &str {
        "completion"
    }

    fn description(&self) -> &str {
        "Inspect, explain, test, and manage declarative completions and world relations."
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
        Signature::build("completion inspect")
            .required("line", SyntaxShape::String, "Command line to inspect.")
            .named(
                "cursor",
                SyntaxShape::Int,
                "Byte offset of cursor (defaults to end of line).",
                Some('c'),
            )
            .input_output_types(vec![(Type::Nothing, Type::record())])
            .category(Category::Core)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let line: String = call.req(engine_state, stack, 0)?;
        let cursor: usize = call
            .get_flag::<i64>(engine_state, stack, "cursor")?
            .map(|n| n.max(0) as usize)
            .unwrap_or(line.len());
        let span = call.head;

        let Some(ans) = answer_line(engine_state, stack, &line, cursor) else {
            return Ok(Value::record(
                record! {
                    "matched" => Value::bool(false, span),
                    "world" => Value::string("local", span),
                    "offers" => Value::list(vec![], span),
                    "sections" => Value::list(vec![], span),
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
                Value::record(
                    record! {
                        "owner" => Value::string(sec.owner.key.join(" "), span),
                        "part" => Value::string(sec.owner.part.to_string(), span),
                        "verdict" => Value::string(format_verdict(&sec.verdict), span),
                        "count" => Value::int(sec.offers.len() as i64, span),
                        "notes" => Value::list(notes, span),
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
        Signature::build("completion why")
            .required("line", SyntaxShape::String, "Command line to explain.")
            .named(
                "cursor",
                SyntaxShape::Int,
                "Byte offset of cursor (defaults to end of line).",
                Some('c'),
            )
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
        let line: String = call.req(engine_state, stack, 0)?;
        let cursor: usize = call
            .get_flag::<i64>(engine_state, stack, "cursor")?
            .map(|n| n.max(0) as usize)
            .unwrap_or(line.len());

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
        Signature::build("completion preview")
            .required("line", SyntaxShape::String, "Command line to preview.")
            .named(
                "cursor",
                SyntaxShape::Int,
                "Byte offset of cursor (defaults to end of line).",
                Some('c'),
            )
            .input_output_types(vec![(Type::Nothing, Type::table())])
            .category(Category::Core)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let line: String = call.req(engine_state, stack, 0)?;
        let cursor: usize = call
            .get_flag::<i64>(engine_state, stack, "cursor")?
            .map(|n| n.max(0) as usize)
            .unwrap_or(line.len());
        let span = call.head;

        let Some(ans) = answer_line(engine_state, stack, &line, cursor) else {
            return Ok(Value::list(vec![], span).into_pipeline_data());
        };

        let rows: Vec<Value> = ans
            .offers()
            .map(|(_, o)| {
                let mut edited = line.clone();
                if o.replace.start <= o.replace.end && o.replace.end <= edited.len() {
                    edited.replace_range(o.replace.clone(), &o.insert);
                }
                Value::record(
                    record! {
                        "value" => Value::string(o.value.clone(), span),
                        "line" => Value::string(edited, span),
                    },
                    span,
                )
            })
            .collect();
        Ok(Value::list(rows, span).into_pipeline_data())
    }
}

#[derive(Clone)]
pub struct CompletionRelationSet;

impl Command for CompletionRelationSet {
    fn name(&self) -> &str {
        "completion relation set"
    }

    fn description(&self) -> &str {
        "Publish a relation into the completion world inventory from piped values."
    }

    fn signature(&self) -> Signature {
        Signature::build("completion relation set")
            .required(
                "name",
                SyntaxShape::String,
                "Relation name (e.g. `tmux.sessions`).",
            )
            .named(
                "world",
                SyntaxShape::String,
                "Target world name (defaults to `local`).",
                Some('w'),
            )
            .named(
                "keys",
                SyntaxShape::List(Box::new(SyntaxShape::String)),
                "Key column names for keyed relations.",
                Some('k'),
            )
            .named(
                "version",
                SyntaxShape::String,
                "Version tag for this snapshot.",
                Some('v'),
            )
            .input_output_types(vec![(Type::Any, Type::Nothing)])
            .category(Category::Core)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let name: String = call.req(engine_state, stack, 0)?;
        let world = parse_world(call.get_flag(engine_state, stack, "world")?);
        let keys: Vec<String> = call
            .get_flag(engine_state, stack, "keys")?
            .unwrap_or_default();
        let version: String = call
            .get_flag(engine_state, stack, "version")?
            .unwrap_or_else(|| "1".into());
        let val = input.into_value(call.head)?;
        let rel = relation_from_value(val, keys, version).map_err(|msg| {
            ShellError::Generic(GenericError::new(
                "Invalid completion relation",
                msg,
                call.head,
            ))
        })?;
        publish_relation(&engine_state.inventory, world, name, rel);
        Ok(PipelineData::empty())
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
            let w: Option<String> = call.opt(engine_state, stack, 1)?;
            Admission::Known(parse_world(Some(w.unwrap_or_else(|| dest.clone()))))
        };
        engine_state.inventory.admit(dest, admission);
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
        "List and validate all loaded `export complete` and `export syntax` declarations."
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
        for (_, id) in engine_state.all_completion_exports(&[]) {
            let export = engine_state.get_completion_export(id);
            let (kind, detail) = match &export.compiled {
                nu_protocol::CompiledCompletion::Spec(spec) => (
                    "complete",
                    format!(
                        "profile={}, slots={}, rules={}",
                        spec.profile().name,
                        spec.slots().len(),
                        spec.rules().len()
                    ),
                ),
                nu_protocol::CompiledCompletion::Syntax(g) => (
                    "syntax",
                    format!(
                        "alphabet={:?}, captures={}",
                        g.alphabet(),
                        g.capture_names().len()
                    ),
                ),
            };
            rows.push(Value::record(
                record! {
                    "name" => Value::string(export.name.clone(), span),
                    "kind" => Value::string(kind, span),
                    "summary" => Value::string(detail, span),
                },
                span,
            ));
        }
        Ok(Value::list(rows, span).into_pipeline_data())
    }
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
        } => format!("blocked `{candidate}` by {} with `{other}`", rule.name()),
        Note::AlreadyGiven(opt) => format!("already given `{opt}`"),
        Note::MissingObligation(rule, group) => {
            format!("missing {} obligation: {}", rule.name(), group.join(", "))
        }
        Note::Spent { candidate } => format!("spent `{candidate}`"),
    }
}
