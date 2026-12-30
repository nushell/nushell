use std::{io::Write, sync::Arc};

use nu_ansi_term::Style;
use nu_parser::parse;
use nu_protocol::{
    ast::Expr,
    engine::{EngineState, Stack, StateWorkingSet},
};
use reedline::{
    AutoPairs, CwdAwareHinter, DefaultPrompt, DefaultPromptSegment, EditCommand, Emacs,
    FileBackedHistory, Hinter, History, HistoryItem, Reedline, Signal,
};

use super::ExternalHinter;
use crate::{
    NuHighlighter,
    pty_harness::{PtyChild, Then, spawn_pty_test},
};

const CHILD_SCENARIO: &str = "NU_REEDLINE_HINT_PTY_SCENARIO";
const TEST_FILTER: &str = "hints::auto_pair_integration_tests::reedline_hint_closers_pty";
const PAIRS: [(char, char); 6] = [
    ('(', ')'),
    ('[', ']'),
    ('{', '}'),
    ('"', '"'),
    ('\'', '\''),
    ('`', '`'),
];

#[test]
fn reedline_hint_closers_pty() {
    if let Ok(scenario) = std::env::var(CHILD_SCENARIO) {
        run_read_line_child(&scenario);
        return;
    }

    // With the whole hint accepted there is none left to see, and the painter writes only the cells
    // that changed, not the line again. The query and the result carry the accepted text.
    let mut cwd = spawn_pty_child("cwd");
    send_and_expect(&mut cwd, b"", "(gs", 3, "tat).branch");
    send_and_expect(&mut cwd, b"\x1b[1;5C", "(gstat", 6, ").branch");
    send_and_expect(&mut cwd, b"\x1b[1;5C", "(gstat)", 7, ".branch");
    send_and_expect(
        &mut cwd,
        b"\x06",
        "(gstat).branch",
        "(gstat).branch".len(),
        "",
    );
    send_and_wait(&mut cwd, b"\r", "__REEDLINE_RESULT__(gstat).branch");
    cwd.wait_success();

    let mut cwd_whole = spawn_pty_child("cwd-whole");
    send_and_expect(&mut cwd_whole, b"", "(gs", 3, "tat).branch");
    send_and_expect(
        &mut cwd_whole,
        b"\x06",
        "(gstat).branch",
        "(gstat).branch".len(),
        "",
    );
    send_and_wait(&mut cwd_whole, b"\r", "__REEDLINE_RESULT__(gstat).branch");
    cwd_whole.wait_success();

    // A hint from the external closure continues the text before the cursor, so it can replace
    // an auto-paired closer after it and insert its own closing quote instead.
    let mut external = spawn_pty_child("external-quote");
    send_and_expect(&mut external, b"", r#"print "pa"#, 9, r#"ir test one""#);
    send_and_expect(&mut external, b"\x06", "print \"pair test one\"", 21, "");
    send_and_wait(
        &mut external,
        b"\r",
        "__REEDLINE_RESULT__print \"pair test one\"",
    );
    external.wait_success();

    let mut interpolation_array = spawn_pty_child("interpolation-array");
    send_and_expect(
        &mut interpolation_array,
        b"",
        r#"echo $"([1"#,
        10,
        " 2] | length)\"",
    );
    send_and_expect(
        &mut interpolation_array,
        b"\x06",
        r#"echo $"([1 2] | length)""#,
        r#"echo $"([1 2] | length)""#.len(),
        "",
    );
    send_and_wait(
        &mut interpolation_array,
        b"\r",
        r#"__REEDLINE_RESULT__echo $"([1 2] | length)""#,
    );
    interpolation_array.wait_success();

    let mut interpolation_record = spawn_pty_child("interpolation-record");
    send_and_expect(
        &mut interpolation_record,
        b"",
        r#"echo $"([{x: 1"#,
        14,
        ", y: 2}] | length)\"",
    );
    send_and_expect(
        &mut interpolation_record,
        b"\x06",
        r#"echo $"([{x: 1, y: 2}] | length)""#,
        r#"echo $"([{x: 1, y: 2}] | length)""#.len(),
        "",
    );
    send_and_wait(
        &mut interpolation_record,
        b"\r",
        r#"__REEDLINE_RESULT__echo $"([{x: 1, y: 2}] | length)""#,
    );
    interpolation_record.wait_success();

    for (index, quote) in ['"', '\'', '`'].into_iter().enumerate() {
        let scenario = format!("quote-{index}");
        let mut child = spawn_pty_child(&scenario);
        let hint = format!("lo{quote}");
        let result = format!("echo {quote}hello{quote}");
        let prefix = format!("echo {quote}hel");
        send_and_expect(&mut child, &[], &prefix, prefix.len(), &hint);
        match index {
            0 => {
                send_and_expect(&mut child, b"\x06", &result, result.len(), "");
            }
            1 => {
                let with_text = format!("echo {quote}hello");
                send_and_expect(
                    &mut child,
                    b"\x1b[1;5C",
                    &with_text,
                    with_text.len(),
                    &quote.to_string(),
                );
                send_and_expect(&mut child, b"\x1b[1;5C", &result, result.len(), "");
            }
            _ => {
                let with_text = format!("echo {quote}hello");
                send_and_expect(
                    &mut child,
                    b"\x1b[1;5C",
                    &with_text,
                    with_text.len(),
                    &quote.to_string(),
                );
                send_and_expect(&mut child, b"\x06", &result, result.len(), "");
            }
        }
        send_and_wait(&mut child, b"\r", &format!("__REEDLINE_RESULT__{result}"));
        child.wait_success();
    }
}

fn run_read_line_child(scenario: &str) {
    let mut history = FileBackedHistory::new(16).expect("in-memory history");
    let (source, cursor, candidate, external) = match scenario {
        "cwd" | "cwd-whole" => ("(gs)".to_owned(), 3, "(gstat).branch".to_owned(), false),
        "external-quote" => ("print \"pa\"".to_owned(), 9, String::new(), true),
        "interpolation-array" => (
            r#"echo $"([1])""#.to_owned(),
            10,
            r#"echo $"([1 2] | length)""#.to_owned(),
            false,
        ),
        "interpolation-record" => (
            r#"echo $"([{x: 1}])""#.to_owned(),
            14,
            r#"echo $"([{x: 1, y: 2}] | length)""#.to_owned(),
            false,
        ),
        "quote-0" => quote_case('"'),
        "quote-1" => quote_case('\''),
        "quote-2" => quote_case('`'),
        other => panic!("unknown PTY scenario {other}"),
    };

    if !external {
        history
            .save(HistoryItem::from_command_line(candidate))
            .expect("seed history");
    }

    let hinter: Box<dyn Hinter> = if external {
        Box::new(make_external_hinter())
    } else {
        Box::new(CwdAwareHinter::default())
    };
    let hinter = RecordingHinter { inner: hinter };

    let mut editor = Reedline::create()
        .with_edit_mode(Box::<Emacs>::default())
        .with_history(Box::new(history))
        .with_auto_pairs(AutoPairs::new(PAIRS))
        .with_highlighter(Box::new(NuHighlighter::new(
            Arc::new(nu_cmd_lang::create_default_context()),
            Arc::new(Stack::new()),
        )))
        .with_hinter(Box::new(hinter))
        .with_cwd(Some("/tmp".to_owned()))
        .with_ansi_colors(false);
    editor.run_edit_commands(&[
        EditCommand::InsertString(source),
        EditCommand::MoveToPosition {
            position: cursor,
            select: false,
        },
    ]);

    // No path in the prompt: in a deep checkout it would wrap the hint, and the painter moves the
    // cursor where a line wraps, in the middle of the text this looks for.
    let signal = editor
        .read_line(&DefaultPrompt::new(
            DefaultPromptSegment::Empty,
            DefaultPromptSegment::Empty,
        ))
        .expect("read line through the PTY");
    let Signal::Success(buffer) = signal else {
        panic!("expected successful submission, got {signal:?}");
    };
    drop(editor);
    match scenario {
        "cwd" => {
            assert_eq!(buffer, "(gstat).branch");
        }
        "cwd-whole" => {
            assert_eq!(buffer, "(gstat).branch");
        }
        "external-quote" => {
            assert_eq!(buffer, "print \"pair test one\"");
        }
        "interpolation-array" => {
            assert_eq!(buffer, r#"echo $"([1 2] | length)""#);
        }
        "interpolation-record" => {
            assert_eq!(buffer, r#"echo $"([{x: 1, y: 2}] | length)""#);
        }
        _ => {
            let quote = match scenario {
                "quote-0" => '"',
                "quote-1" => '\'',
                "quote-2" => '`',
                _ => unreachable!(),
            };
            assert_eq!(buffer, format!("echo {quote}hello{quote}"));
        }
    }
    println!("__REEDLINE_RESULT__{buffer}");
}

fn quote_case(quote: char) -> (String, usize, String, bool) {
    let source = format!("echo {quote}hel{quote}");
    let cursor = source.len() - quote.len_utf8();
    let candidate = format!("echo {quote}hello{quote}");
    (source, cursor, candidate, false)
}

fn make_external_hinter() -> ExternalHinter {
    let mut engine_state = nu_cmd_lang::create_default_context();
    let closure = parse_closure(
        &mut engine_state,
        r#"{|ctx|
            if $ctx.line == 'print "pa' and $ctx.pos == 9 {
                'ir test one"'
            } else {
                ''
            }
        }"#,
    );
    ExternalHinter::new(
        Arc::new(engine_state),
        Arc::new(Stack::new()),
        closure,
        Style::new(),
    )
}

fn parse_closure(engine_state: &mut EngineState, source: &str) -> nu_protocol::engine::Closure {
    let mut working_set = StateWorkingSet::new(engine_state);
    let parsed = parse(&mut working_set, None, source.as_bytes(), false);
    assert!(
        working_set.parse_errors.is_empty(),
        "{:#?}",
        working_set.parse_errors
    );
    let expression = &parsed.pipelines[0].elements[0].expr.expr;
    let Expr::Closure(block_id) = expression else {
        panic!("expected a closure expression");
    };
    let closure = nu_protocol::engine::Closure {
        block_id: *block_id,
        captures: vec![],
    };
    engine_state
        .merge_delta(working_set.render())
        .expect("merge parsed closure");
    closure
}

struct RecordingHinter {
    inner: Box<dyn Hinter>,
}

impl Hinter for RecordingHinter {
    fn handle(
        &mut self,
        line: &str,
        pos: usize,
        history: &dyn History,
        use_ansi_coloring: bool,
        cwd: &str,
    ) -> String {
        let rendered = self
            .inner
            .handle(line, pos, history, use_ansi_coloring, cwd);
        let marker = format!("\r\n__REEDLINE_QUERY__{line:?}@{pos}\r\n");
        std::io::stderr()
            .write_all(marker.as_bytes())
            .expect("write query marker to PTY");
        rendered
    }

    fn complete_hint(&self) -> String {
        self.inner.complete_hint()
    }

    fn next_hint_token(&self) -> String {
        self.inner.next_hint_token()
    }

    fn continues_text_before_cursor(&self) -> bool {
        self.inner.continues_text_before_cursor()
    }
}

fn spawn_pty_child(scenario: &str) -> PtyChild {
    spawn_pty_test(TEST_FILTER, CHILD_SCENARIO, scenario)
}

fn send_and_wait(child: &mut PtyChild, keys: &[u8], expected: &str) {
    child.write_keys(keys);
    child.wait_for(expected, Then::Nothing);
}

fn send_and_expect(
    child: &mut PtyChild,
    keys: &[u8],
    query_line: &str,
    query_pos: usize,
    visible_hint: &str,
) {
    child.write_keys(keys);
    let marker = format!("__REEDLINE_QUERY__{query_line:?}@{query_pos}");
    child.wait_for(&marker, Then::PaintShowing(visible_hint));
}
