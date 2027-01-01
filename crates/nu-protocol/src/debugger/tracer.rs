//! Prints the statements of a script as they run, like `set -x` in Bash. Used by `debug trace`.

use crate::{
    PipelineExecutionData, ShellError, Span, Value,
    ast::{Block, Expr, Expression, Traverse},
    debugger::Debugger,
    engine::{Argument, EngineState, Stack, StateWorkingSet},
    ir::{Instruction, IrBlock},
};
use nu_utils::{escape_quote_string, needs_quoting};
use std::{collections::HashMap, io::Write, sync::Arc, thread::ThreadId};

/// Commands that only define something while parsing. They do nothing when they run.
pub const DEFINITIONS: &[&str] = &[
    "alias",
    "const",
    "def",
    "export",
    "export alias",
    "export const",
    "export def",
    "export extern",
    "export module",
    "export type",
    "export use",
    "extern",
    "module",
    "type",
    "use",
];

/// Prints every statement to stderr before it runs. The arguments of an external command are also
/// printed with their values, so that the command can be copied and run again.
#[derive(Debug, Default)]
pub struct Tracer {
    /// `par-each` and jobs run blocks at the same time.
    threads: HashMap<ThreadId, Vec<Frame>>,
    /// The statements of the blocks that have run so far, by the position of the block.
    statements: HashMap<(usize, usize), Arc<[Span]>>,
}

/// A block that is running.
#[derive(Debug)]
struct Frame {
    /// Everything that can run as a part of this block, also in the blocks of `if` or `for`.
    /// Outer statements come before the ones in them.
    statements: Arc<[Span]>,
    /// The statements that are running, from the outside in.
    running: Vec<Span>,
    /// The arguments collected for the next call.
    args: Vec<String>,
}

impl Debugger for Tracer {
    fn enter_block(&mut self, engine_state: &EngineState, block: &Block) {
        let statements = match block.span {
            Some(span) => self
                .statements
                .entry((span.start, span.end))
                .or_insert_with(|| find_statements(engine_state, block, span))
                .clone(),
            None => Arc::default(),
        };
        self.frames().push(Frame {
            statements,
            running: vec![],
            args: vec![],
        });
    }

    fn leave_block(&mut self, _engine_state: &EngineState, _block: &Block) {
        let frames = self.frames();
        frames.pop();
        if frames.is_empty() {
            self.threads.remove(&std::thread::current().id());
        }
    }

    fn enter_instruction(
        &mut self,
        engine_state: &EngineState,
        _stack: &Stack,
        ir_block: &IrBlock,
        instruction_index: usize,
        _registers: &[PipelineExecutionData],
    ) {
        let frames = self.frames();
        let Some((frame, outer)) = frames.split_last_mut() else {
            return;
        };
        if frame.statements.is_empty() {
            return;
        }
        let depth: usize = outer.iter().map(|frame| frame.running.len()).sum();
        let span = ir_block.spans[instruction_index];

        let current: Vec<Span> = frame
            .statements
            .iter()
            .copied()
            .filter(|statement| statement.contains_span(span))
            .collect();
        // Some instructions belong to the block instead of a statement, and the redirection of a
        // statement can come from the one around it.
        let instruction = &ir_block.instructions[instruction_index];
        let is_redirection = matches!(
            instruction,
            Instruction::RedirectOut { .. } | Instruction::RedirectErr { .. }
        );
        if !current.is_empty() && !is_redirection {
            for (index, statement) in current.iter().enumerate() {
                if !frame.running.contains(statement) {
                    print_line(depth + index, &source_line(engine_state, *statement));
                }
            }
            frame.running = current;
        }

        if let Instruction::Call { decl_id, .. } = instruction {
            let args = std::mem::take(&mut frame.args);
            if engine_state.get_decl(*decl_id).name() == "run-external"
                && frame
                    .running
                    .last()
                    .is_some_and(|statement| has_values(engine_state, *statement))
            {
                let command = args.join(" ");
                print_line(depth + frame.running.len(), &format!("=> ^{command}"));
            }
        }
    }

    fn leave_instruction(
        &mut self,
        _engine_state: &EngineState,
        stack: &Stack,
        ir_block: &IrBlock,
        instruction_index: usize,
        _registers: &[PipelineExecutionData],
        error: Option<&ShellError>,
    ) {
        if error.is_some()
            || !matches!(
                ir_block.instructions[instruction_index],
                Instruction::PushPositional { .. } | Instruction::AppendRest { .. }
            )
        {
            return;
        }
        let Some(frame) = self.frames().last_mut() else {
            return;
        };
        if frame.statements.is_empty() {
            return;
        }
        // The instruction has collected the argument, also if it was a stream, and put it on top.
        let len = stack.arguments.get_base();
        match stack.arguments.get_args(len.saturating_sub(1), len.min(1)) {
            [Argument::Positional { val, .. }] => frame.args.push(display_arg(val)),
            [
                Argument::Spread {
                    vals: Value::List { vals, .. },
                    ..
                },
            ] => frame.args.extend(vals.iter().map(display_arg)),
            _ => {}
        }
    }
}

impl Tracer {
    fn frames(&mut self) -> &mut Vec<Frame> {
        self.threads.entry(std::thread::current().id()).or_default()
    }
}

/// Whether the source of `statement` says less than the values it runs with.
fn has_values(engine_state: &EngineState, statement: Span) -> bool {
    engine_state
        .get_span_contents(statement)
        .iter()
        .any(|byte| matches!(byte, b'$' | b'('))
}

fn find_statements(engine_state: &EngineState, block: &Block, span: Span) -> Arc<[Span]> {
    // The standard library and hooks aren't a part of the script.
    let is_script = engine_state
        .files()
        .find(|file| file.covered_span.contains_span(span))
        .is_some_and(|file| {
            !file.name.starts_with("std/")
                && !file.name.starts_with("std-rfc/")
                && !file.name.ends_with(" hook")
        });
    if !is_script {
        return Arc::default();
    }

    let working_set = StateWorkingSet::new(engine_state);
    let mut statements = statements_of(&working_set, block);
    block.flat_map(
        &working_set,
        &|expr: &Expression| match &expr.expr {
            // The value of `let` is a block as well, whose only statement starts with the value.
            Expr::Block(id) | Expr::Closure(id) => {
                statements_of(&working_set, working_set.get_block(*id))
                    .into_iter()
                    .filter(|statement| statement.start != expr.span.start)
                    .collect()
            }
            _ => vec![],
        },
        &mut statements,
    );
    statements.sort_unstable_by_key(|span| (span.start, std::cmp::Reverse(span.end)));
    statements.dedup();
    statements.into()
}

fn statements_of(working_set: &StateWorkingSet, block: &Block) -> Vec<Span> {
    let is_definition = |expr: &Expression| {
        matches!(&expr.expr, Expr::Call(call)
            if DEFINITIONS.contains(&working_set.get_decl(call.decl_id).name()))
    };
    block
        .pipelines
        .iter()
        .flat_map(|pipeline| match pipeline.elements.as_slice() {
            // The parser wraps a whole block like this if it uses `$in`.
            [element]
                if let Expr::Collect(_, body) = &element.expr.expr
                    && let Expr::Subexpression(id) = &body.expr =>
            {
                statements_of(working_set, working_set.get_block(*id))
            }
            [first, ..] if is_definition(&first.expr) => vec![],
            [first, .., last] => vec![first.expr.span.merge(last.expr.span)],
            [only] => vec![only.expr.span],
            [] => vec![],
        })
        .collect()
}

/// The first line of a statement.
fn source_line(engine_state: &EngineState, statement: Span) -> String {
    let source = String::from_utf8_lossy(engine_state.get_span_contents(statement)).into_owned();
    match source.split_once('\n') {
        Some((first, _)) => format!("{} …", first.trim_end()),
        None => source,
    }
}

fn display_arg(value: &Value) -> String {
    match value {
        Value::String { val, .. }
            if val.is_empty() || needs_quoting(val) || val.starts_with('~') =>
        {
            escape_quote_string(val)
        }
        // The text that `run-external` passes on.
        value => match value.coerce_str() {
            Ok(text) => text.into_owned(),
            Err(_) => value.to_expanded_string(" ", &crate::Config::default()),
        },
    }
}

fn print_line(depth: usize, text: &str) {
    // Nothing can be done if stderr is closed, and the script should still run.
    let _ = writeln!(
        std::io::stderr(),
        "+ {:indent$}{text}",
        "",
        indent = depth * 2
    );
}
