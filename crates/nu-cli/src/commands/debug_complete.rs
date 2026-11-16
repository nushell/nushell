use super::commandline::extract_input_buffer;
use crate::completions::{
    CompletionCache, CompletionEngine, Trace, UsageIndex, flush_completion_warnings, history_reader,
};
use nu_engine::command_prelude::*;
use nu_utils::time::Instant;
use std::sync::{Arc, OnceLock};

/// What this command remembers between runs, as the line editor remembers between prompts: so
/// that `cached` can say a source was answered from it.
static CACHE: OnceLock<CompletionCache> = OnceLock::new();

/// What the history says about the commands, arguments and directories the user uses, as the
/// line editor ranks by it: read here, from the history the configuration names.
fn learned_usage(engine_state: &EngineState) -> Option<Arc<UsageIndex>> {
    // Read again only when the history has grown, as the line editor's completer reads it: a
    // scan of a large history would be most of what a trace times.
    static LEARNED: std::sync::Mutex<Option<Arc<UsageIndex>>> = std::sync::Mutex::new(None);
    let history = history_reader(engine_state)?()?;
    let len = history.count_all().unwrap_or_default();
    let mut learned = LEARNED.lock().ok()?;
    if let Some(usage) = learned.as_ref().filter(|usage| usage.len() == len) {
        return Some(Arc::clone(usage));
    }
    let usage = Arc::new(UsageIndex::scan(history.as_ref(), |name| {
        engine_state.find_decl(name.as_bytes(), &[]).is_some()
    }));
    *learned = Some(Arc::clone(&usage));
    Some(usage)
}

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
- `shown`: the suggestions, in order, as `commandline complete --explain` reports them. This command
  reads the history, so the `used` term of `why` is the frecency of the candidate there.
- `message`: why there is nothing to suggest, when a completer or a delegated source said so. It is
  what the line editor shows on its hint line.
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
- `ran`, `cached`, `refused` and `timed_out`: the `evaluation` source, which runs the pipeline before the
  cursor to complete from its data (as in `ls | where type == `). It `ran` it, took what it ran a moment ago
  from the cache (`cached`), `refused` to run it because it may write (the `error` says why), or
  stopped it past its time budget (`timed_out`). `candidates` is the rows it read.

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
        // A line given as an argument stands for the same line given as input.
        let input = match call.opt::<Spanned<String>>(engine_state, stack, 0)? {
            Some(line) => PipelineData::value(Value::string(line.item, line.span), None),
            None => input,
        };
        let (line, end) =
            extract_input_buffer(&input, engine_state, head, input.span().unwrap_or(head))?;
        let (line, cursor) = match call.get_flag::<i64>(engine_state, stack, "cursor")? {
            Some(at) => (line.into_owned(), usize::try_from(at).unwrap_or(0)),
            // Only a line given as input has a marker; the current commandline is as it is.
            None => match (&input, line.strip_suffix('|')) {
                (PipelineData::Value(..), Some(marked)) => (marked.to_owned(), marked.len()),
                _ => (line.into_owned(), end),
            },
        };
        let cursor = line.floor_char_boundary(cursor.min(line.len()));

        let trace = Trace::default();
        let started = Instant::now();
        let engine = CompletionEngine::new(engine_state, stack)
            .caching_in(CACHE.get_or_init(CompletionCache::default))
            .traced(trace.clone())
            .with_usage(learned_usage(engine_state));
        let shown = engine.fetch_completions_for_editor(&line, cursor);
        let message = engine.message();
        let elapsed = started.elapsed();
        flush_completion_warnings(engine_state, stack);

        let mut report = record! {
            "line" => Value::string(line, head),
            "cursor" => Value::int(cursor as i64, head),
        };
        report.extend(trace.finish(head));
        report.insert(
            "shown",
            Value::list(
                shown
                    .into_iter()
                    .map(|suggestion| suggestion.explain(head))
                    .collect(),
                head,
            ),
        );
        if let Some(message) = message {
            report.insert("message", Value::string(message, head));
        }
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

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_examples() -> nu_test_support::Result {
        nu_test_support::test().examples(DebugComplete)
    }
}
