use super::commandline::extract_input_buffer;
use crate::completions::{
    CompletionCache, CompletionEngine, Trace,
    declared::answer_line,
    history_reader,
    on_demand::{OnDemand, Wait, with_modules},
    tables::table_cache,
};
use nu_completion::Answer;
use nu_engine::command_prelude::*;
use nu_utils::time::Instant;
use std::sync::{Arc, OnceLock};

/// Shared cache across `debug complete` invocations so `cached` reflects cross-run hits and
/// history frecency is scanned only when the history grows.
static CACHE: OnceLock<CompletionCache> = OnceLock::new();

#[derive(Clone)]
pub struct DebugComplete;

impl Command for DebugComplete {
    fn name(&self) -> &str {
        "debug complete"
    }

    fn description(&self) -> &str {
        "Trace how a line is completed: how it was read, which sources were asked and what each \
         did, what was dropped, and what is shown."
    }

    fn extra_description(&self) -> &str {
        "The line is completed as `commandline complete` completes it, with the cursor at its \
end. Without input, the current commandline is completed at its cursor. `--cursor` puts the cursor \
at a byte of the line instead, and wins over a marker. A `|` that ends a line given as input marks \
the cursor and is not part of the line, so `'git checkout |'` completes the arguments of \
`git checkout`; write `||` to complete after a pipe.

The record holds:

- `line` and `cursor`: what was completed, without the marker.
- `target`: the `{start, end}` range of the line that a suggestion replaces.
- `site`: what is completed. Its `kind` is what a completer reads as `place.kind`; its `command`
  is the command whose argument it is, with its `kind` (built-in, custom, external, ...) and the
  `completer` it declares for the whole call; its `parameter` is the argument it is, with the
  `shape` and `completer` declared for it; its `input` is the type and columns piped in.
- `inputs`: the `token`, `place` and `buffer` a custom completer is handed here, whichever it
  declares.
- `sources`: every source, in the order it was considered. A line may be read more than one way
  (`git ch` is also the argument `ch` of `git`); `reading` says which, and `other_sites` has the
  `site` and `inputs` of the readings after the first.
- `dropped`: some of the candidates that matching removed (`dropped_total` counts them all),
  with the `source` that offered each and the `reason`.
- `shown`: the suggestions, in order, each a record that says where it came from and how it
  ranked: `source` names the completer (`command`, `flag`, `file`, `custom: <name>`, `external
  completer`, `delegated: ...`), `score` is the total of the fuzzy ranking and `why` its nonzero
  terms (`matched`, `prefix`, `exact`, `basename`, `hidden`, `typo`, `used`, `git`). `used` is the
  frecency of the candidate: how often and how lately the history says a command, argument or
  directory is used (a use in the last hour counts four times, in the last day twice, in the last
  week half and older a quarter). Both are `null` for a completion that was not ranked, such as
  the unfiltered list of a custom completer or any completion under the `prefix` algorithm.
- `message`: why there is nothing to suggest, when a completer or a delegated source said so. It is
  what the line editor shows on its hint line.
- `declared`: how the `extern`s declared for the command read the line, or `null` where none is.
  Its `sections` are the parts of the call that were read (`owner`, `part`), each with its
  `verdict`, how many offers it made, its `notes`, and the `source` its offers came from with that
  source's `refresh` state. Its `offers` are what they offered, each with the `line` that taking
  it makes.
- `kept`: what completion keeps of the sources it asked: each `source`, how fresh it is, how it
  `refresh`es, its `age`, and the files `watched` for a change that ends it.
- `elapsed`: the time all this took.

Each source has a `name`, which is the `source` of the suggestions it offers; a `role`, `primary`
or `fallback` (asked only because the sources before it left the slot open, such as files after
nothing answered); and an `outcome`:

- `answered`: it offered `candidates`, of which matching `kept` some. A source that matches while
  it reads, such as the files, counts the candidates it kept.
- `declined`: it had nothing to say, so the next was asked.
- `skipped`: an earlier source answered, so it was not asked.
- `failed`: a custom completer's block failed; `error` is the error.
- `needs_terminal`: an `@interactive` completer, which this command does not run.
- `ran` and `refused`: the `evaluation` source, which reads the values before the cursor to complete
  from them (as in `$files | where type == `). It `ran`, reading them, or `refused` because the line
  before the cursor calls a command or a program, which completion never runs (the `error` says
  which). `candidates` is the rows it read.

`cached` says whether the cache answered (`hit`) or the source had to look (`miss`), or `none`
where it keeps nothing. The cache is this command's own, kept between its runs as the line
editor keeps its own between prompts; it is empty the first time. A custom completer's source also has `handed`, the inputs it declares;
`raw`, what it returned before it was read; and `faults`, the parts of that which were not used
as given, with the `reason` and the position `at` in the returned list."
    }

    fn signature(&self) -> Signature {
        Signature::build(self.name())
            .input_output_types(vec![
                (Type::String, Type::record()),
                (Type::Nothing, Type::record()),
            ])
            .optional(
                "line",
                SyntaxShape::String,
                "The line to complete, in place of the input or the current commandline. A `|` at its end marks the cursor.",
            )
            .named(
                "cursor",
                SyntaxShape::Int,
                "Complete with the cursor at this byte of the line, instead of at its end.",
                Some('c'),
            )
            .category(Category::Debug)
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["completion", "completer", "explain", "trace", "why"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let input = match call.opt::<Spanned<String>>(engine_state, stack, 0)? {
            Some(line) => PipelineData::value(Value::string(line.item, line.span), None),
            None => input,
        };
        let (line, end) =
            extract_input_buffer(&input, engine_state, head, input.span().unwrap_or(head))?;
        let (line, cursor) = match call.get_flag::<i64>(engine_state, stack, "cursor")? {
            Some(at) => (line.into_owned(), usize::try_from(at).unwrap_or(0)),
            None => match (&input, line.strip_suffix('|')) {
                (PipelineData::Value(..), Some(marked)) => (marked.to_owned(), marked.len()),
                _ => (line.into_owned(), end),
            },
        };
        let cursor = line.floor_char_boundary(cursor.min(line.len()));
        // The completion modules the line names, as the prompt has them loaded.
        let on_demand = OnDemand::of_session(engine_state);
        on_demand.read_now(engine_state, &stack.get_config(engine_state));
        let base = Arc::new(engine_state.clone());
        let loaded = with_modules(Some(&on_demand), &base, &line, Wait::Yes);
        let engine_state = &*loaded;

        let cache = CACHE.get_or_init(CompletionCache::default);
        if let Some(history) = history_reader(engine_state).and_then(|reader| reader()) {
            cache.learn_usage_from(history.as_ref(), |name| {
                engine_state.find_decl(name.as_bytes(), &[]).is_some()
            });
        }
        let trace = Trace::default();
        let started = Instant::now();
        let engine = CompletionEngine::new(engine_state, stack)
            .caching_in(cache)
            .traced(trace.clone())
            .with_usage(cache.usage());
        // A script waits for slow sources, as `declared` below does, rather than answering
        // without them the way a prompt that keeps being typed at would.
        let shown = crate::completions::host::patiently(|| {
            engine.fetch_completions_for_editor(&line, cursor)
        });
        let message = engine.message(!shown.is_empty());
        let elapsed = started.elapsed();
        let declared = answer_line(engine_state, stack, &line, cursor).map_or_else(
            || Value::nothing(head),
            |answer| declared(&answer, &line, head),
        );

        let mut report = record! {
            "line" => Value::string(line, head),
            "cursor" => Value::int(cursor as i64, head),
        };
        report.extend(trace.finish(head));
        report.insert(
            "shown",
            Value::list(shown.into_iter().map(|s| s.explain(head)).collect(), head),
        );
        if let Some(message) = message {
            report.insert("message", Value::string(message, head));
        }
        report.insert("declared", declared);
        report.insert("kept", kept(engine_state, head));
        report.insert(
            "elapsed",
            Value::duration(i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX), head),
        );
        Ok(Value::record(report, head).into_pipeline_data())
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Complete a partial command name; a `|` at the end of the line marks the cursor.",
                example: "'str up|' | debug complete | get shown.value",
                result: Some(Value::test_list(vec![
                    Value::test_string("str upcase"),
                    Value::test_string("str uppercase"),
                ])),
            },
            Example {
                description: "Say where each completion came from; `score` is the total of the \
                              terms in `why`.",
                example: "def my-bar [] {}; 'my-b' | debug complete | get shown | select value source",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "value" => Value::test_string("my-bar"),
                    "source" => Value::test_string("command"),
                })])),
            },
            Example {
                description: "See what the command source did for an argument.",
                example: "'str up' | debug complete | get sources | where name == command | select outcome kept",
                result: Some(Value::test_list(vec![Value::test_record(record! {
                    "outcome" => Value::test_string("answered"),
                    "kept" => Value::test_int(2),
                })])),
            },
            Example {
                description: "See what a custom completer is attached to and what it is handed.",
                example: "def pick [place: record] { [a b] }; def cmd [x: string@pick] {}; \
                          'cmd |' | debug complete | get inputs.place | select kind shape index",
                result: Some(Value::test_record(record! {
                    "kind" => Value::test_string("positional"),
                    "shape" => Value::test_string("string"),
                    "index" => Value::test_int(0),
                })),
            },
            Example {
                description: "See which token is under the cursor.",
                example: "'str up' | debug complete | get inputs.token | select text kind",
                result: Some(Value::test_record(record! {
                    "text" => Value::test_string("up"),
                    "kind" => Value::test_string("value"),
                })),
            },
            Example {
                description: "Put the cursor in the middle of the line and read the span it completes.",
                example: "'ls Cargo.toml' | debug complete --cursor 4 | get target",
                result: Some(Value::test_record(record! {
                    "start" => Value::test_int(3),
                    "end" => Value::test_int(4),
                })),
            },
        ]
    }
}

/// How the `extern`s declared for the line read it: a section for each part of the call that
/// was read, with its verdict and where its offers came from, and each offer with the line that
/// taking it makes.
fn declared(answer: &Answer, line: &str, span: Span) -> Value {
    let text =
        |text: Option<&str>| text.map_or_else(|| Value::nothing(span), |s| Value::string(s, span));
    let sections = answer
        .sections
        .iter()
        .map(|section| {
            let notes = (section.notes.iter())
                .map(|note| Value::string(note.to_string(), span))
                .collect();
            let witness = section.witness.as_ref();
            Value::record(
                record! {
                    "owner" => Value::string(section.owner.key.join(" "), span),
                    "part" => Value::string(section.owner.part.to_string(), span),
                    "verdict" => Value::string(section.verdict.to_string(), span),
                    "count" => Value::int(section.offers.len() as i64, span),
                    "notes" => Value::list(notes, span),
                    "source" => text(witness.map(|w| w.relation.as_str())),
                    "refresh" => text(witness.map(|w| w.status.as_str())),
                },
                span,
            )
        })
        .collect();
    let offers = answer
        .offers()
        .map(|(_, offer)| {
            Value::record(
                record! {
                    "value" => Value::string(&offer.value, span),
                    "insert" => Value::string(&offer.insert, span),
                    "description" => text(offer.description.as_deref()),
                    "start" => Value::int(offer.replace.start as i64, span),
                    "end" => Value::int(offer.replace.end as i64, span),
                    "line" => Value::string(offer.splice_into(line), span),
                },
                span,
            )
        })
        .collect();
    Value::record(
        record! {
            "sections" => Value::list(sections, span),
            "offers" => Value::list(offers, span),
        },
        span,
    )
}

/// What completion keeps of the sources it asked: how fresh each is, how it refreshes, how long
/// ago it was fetched and the files whose change ends it.
fn kept(engine_state: &EngineState, span: Span) -> Value {
    let rows = table_cache(engine_state)
        .entries()
        .into_iter()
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

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(DebugComplete)
    }
}
