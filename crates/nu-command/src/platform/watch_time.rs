use crossterm::{
    QueueableCommand,
    cursor::{Hide, MoveTo, Show},
    terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use jiff::ZonedDateTime;
use nu_engine::{ClosureEvalOnce, command_prelude::*};
use nu_protocol::{
    ByteStreamType,
    engine::{Closure, StateWorkingSet},
    format_cli_error, ir,
    shell_error::{generic::GenericError, io::IoError},
};
use nu_utils::{terminal_size, time::Instant};
use std::{
    collections::HashMap,
    io::{IsTerminal, Read, Write},
    sync::mpsc,
    thread,
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const CTRL_C_CHECK_INTERVAL: Duration = Duration::from_millis(100);
const DEFAULT_INTERVAL: Duration = Duration::from_secs(2);
/// How much output of external commands to keep. The rest wouldn't fit on any screen.
const MAX_EXTERNAL_OUTPUT: usize = 1024 * 1024;
/// How long to wait for the rest of the output when a process left in the background still has
/// the pipe open.
const PIPE_TIMEOUT: Duration = Duration::from_millis(200);
const TAB_WIDTH: usize = 8;
/// How many color codes a line takes over from the line above. A style rarely needs more than
/// three, so this only limits output that never resets its colors.
const MAX_OPEN_STYLES: usize = 8;

#[derive(Clone)]
pub struct WatchTime;

impl Command for WatchTime {
    fn name(&self) -> &str {
        "watch time"
    }

    fn description(&self) -> &str {
        "Run a closure again and again and show its latest output on the full screen."
    }

    fn extra_description(&self) -> &str {
        "The screen shows what the closure returns and what its external commands write, cut to \
        the size of the terminal. Errors are shown there too and don't end the command. Press \
        ctrl+c to stop.

External commands don't write to a terminal here, so some of them need a flag to use colors, \
for example `^ls --color=always`. Return text from the closure instead of using `print`."
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["repeat", "monitor", "interval", "periodic", "refresh"]
    }

    fn signature(&self) -> Signature {
        Signature::build("watch time")
            .category(Category::Platform)
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .required(
                "closure",
                SyntaxShape::Closure(None),
                "The closure to run repeatedly.",
            )
            .named(
                "interval",
                SyntaxShape::Duration,
                "The time to wait between two runs (default: 2sec).",
                Some('n'),
            )
            .switch(
                "differences",
                "Highlight what changed since the previous run.",
                Some('d'),
            )
            .switch(
                "no-title",
                "Don't show the line with the interval, the closure and the time.",
                Some('t'),
            )
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let closure: Spanned<Closure> = call.req(engine_state, stack, 0)?;
        let interval: Duration = call
            .get_flag(engine_state, stack, "interval")?
            .unwrap_or(DEFAULT_INTERVAL);
        let differences = call.has_flag(engine_state, stack, "differences")?;
        let no_title = call.has_flag(engine_state, stack, "no-title")?;

        stack.require_stdin(head)?;
        if engine_state.is_background_job() || !std::io::stdout().is_terminal() {
            return Err(ShellError::Generic(
                GenericError::new(
                    "`watch time` needs a terminal",
                    "this command draws on the full screen",
                    head,
                )
                .with_help("use `loop { ...; sleep 2sec }` to run commands without a terminal"),
            ));
        }

        let title = (!no_title).then(|| {
            let interval = Value::duration(interval.as_nanos() as i64, head);
            let source = engine_state.get_span_contents(closure.span);
            format!(
                "Every {}: {}",
                interval.to_expanded_string("", &stack.get_config(engine_state)),
                closure_source(&String::from_utf8_lossy(source))
            )
        });

        let signals = engine_state.signals();
        let io_error = IoError::factory(head, None);
        let mut screen = Screen::enter().map_err(&io_error)?;
        let mut previous = None;

        loop {
            let output = run_closure(engine_state, stack, closure.item.clone(), head)?;
            // Don't draw what an interrupted run left behind.
            signals.check(&head)?;

            let (columns, rows) = terminal_size().unwrap_or((80, 24));
            let (columns, mut rows) = (usize::from(columns), usize::from(rows));
            let title = title.as_deref().filter(|_| rows > 2).map(|title| {
                rows -= 2;
                let now = ZonedDateTime::now().strftime("%F %T").to_string();
                title_line(title, &now, columns)
            });
            let frame = Frame::new(&output, columns, rows);
            let old = previous.as_ref().filter(|_| differences);
            screen
                .draw(title.as_deref(), &frame.lines(old))
                .map_err(&io_error)?;
            previous = Some(frame);

            let mut left = interval;
            while !left.is_zero() {
                let step = left.min(CTRL_C_CHECK_INTERVAL);
                thread::sleep(step);
                left -= step;
                signals.check(&head)?;
            }
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Show the processes that use the most CPU time, updated every 2 seconds.",
                example: "watch time { ps | sort-by cpu --reverse | first 10 }",
                result: None,
            },
            Example {
                description: "Check the disks every 10 seconds and highlight what changed.",
                example: "watch time --interval 10sec --differences { sys disks }",
                result: None,
            },
        ]
    }
}

/// The terminal's alternate screen. Dropping it brings back what was there before, also when the
/// command ends with an error or ctrl+c.
struct Screen(std::io::Stdout);

impl Screen {
    fn enter() -> std::io::Result<Self> {
        // Create the guard first, so that a failure halfway is undone too.
        let mut screen = Self(std::io::stdout());
        screen
            .0
            .queue(EnterAlternateScreen)?
            .queue(Hide)?
            .queue(Clear(ClearType::All))?
            .flush()?;
        Ok(screen)
    }

    /// Draw over the previous frame. Clearing the screen first would make it flicker.
    fn draw(&mut self, title: Option<&str>, lines: &[String]) -> std::io::Result<()> {
        let title = title.into_iter().flat_map(|title| [title, ""]);
        let mut out = self.0.lock();
        out.queue(MoveTo(0, 0))?;
        for (row, line) in title.chain(lines.iter().map(String::as_str)).enumerate() {
            if row > 0 {
                out.write_all(b"\r\n")?;
            }
            // Clear before writing: after a line as wide as the screen, it would remove the last
            // character.
            out.queue(Clear(ClearType::UntilNewLine))?;
            out.write_all(line.as_bytes())?;
            out.write_all(b"\x1b[0m")?;
        }
        out.flush()
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self
            .0
            .queue(Show)
            .and_then(|out| out.queue(LeaveAlternateScreen))
            .and_then(|out| out.flush());
    }
}

/// Run the closure once and return its output as text: first what external commands wrote to
/// stdout and stderr, then the returned value or the error.
fn run_closure(
    engine_state: &EngineState,
    stack: &Stack,
    closure: Closure,
    head: Span,
) -> Result<String, ShellError> {
    let io_error = IoError::factory(head, None);
    let (mut reader, writer) = os_pipe::pipe().map_err(&io_error)?;
    let stderr = writer.try_clone().map_err(&io_error)?;
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("watch time output".into())
        .spawn(move || {
            let mut chunk = [0; 8192];
            // Keep reading after the receiver is gone, so that a process left in the background
            // neither blocks on a full pipe nor dies from a closed one.
            let mut sent = 0;
            while let Ok(len @ 1..) = reader.read(&mut chunk) {
                if sent < MAX_EXTERNAL_OUTPUT {
                    sent += len;
                    let _ = sender.send(chunk[..len].to_vec());
                }
            }
        })
        .map_err(&io_error)?;

    let mut stack = stack
        .captures_to_stack_preserve_out_dest(vec![])
        .reset_pipes()
        .stdout_file(pipe_to_file(writer))
        .stderr_file(pipe_to_file(stderr));
    let result = ClosureEvalOnce::try_new_preserve_out_dest(engine_state, &stack, closure, head)
        .and_then(|closure| closure.run_with_input(PipelineData::empty()))
        .and_then(|data| to_text(engine_state, &mut stack, data, head));
    // Closes our ends of the pipe, so that reading it ends.
    drop(stack);

    // A process left in the background can keep the pipe open and keep writing to it.
    let deadline = Instant::now() + PIPE_TIMEOUT;
    let mut output = vec![];
    while let Some(left) = deadline.checked_duration_since(Instant::now())
        && let Ok(chunk) = receiver.recv_timeout(left)
    {
        output.extend(chunk);
    }
    let mut output = String::from_utf8_lossy(&output).into_owned();
    match result {
        Ok(text) => output.push_str(&text),
        // `exit`, or ctrl+c that only reached the external command, end `watch time` too.
        // Other signals, such as a crash, are shown like any other error.
        Err(error) if error.is_exit() || error.is_ctrl_c() => return Err(error),
        // Like for `^false; ls`, the output of the command says what went wrong.
        Err(ShellError::NonZeroExitCode { .. }) => {}
        Err(error) => {
            let working_set = StateWorkingSet::new(engine_state);
            output.push_str(&format_cli_error(None, &working_set, &error, None));
        }
    }
    Ok(output)
}

#[cfg(unix)]
fn pipe_to_file(writer: os_pipe::PipeWriter) -> std::fs::File {
    std::os::fd::OwnedFd::from(writer).into()
}

#[cfg(windows)]
fn pipe_to_file(writer: os_pipe::PipeWriter) -> std::fs::File {
    std::os::windows::io::OwnedHandle::from(writer).into()
}

/// Format `data` like the prompt would.
fn to_text(
    engine_state: &EngineState,
    stack: &mut Stack,
    data: PipelineData,
    head: Span,
) -> Result<String, ShellError> {
    let is_text = matches!(&data, PipelineData::ByteStream(stream, _)
        if stream.type_() != ByteStreamType::Binary);
    let data = match engine_state.table_decl_id {
        Some(decl_id) if !is_text => {
            let call = ir::Call::build(decl_id, head).finish();
            engine_state
                .get_decl(decl_id)
                .run(engine_state, stack, &call, data)?
        }
        _ => data,
    };
    data.collect_string("\n", &stack.get_config(engine_state))
}

/// The closure's code on one line, without the braces.
fn closure_source(source: &str) -> String {
    let source = source.trim();
    let source = source
        .strip_prefix('{')
        .and_then(|source| source.strip_suffix('}'))
        .unwrap_or(source);
    source.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `title` on the left and `time` on the right, or only as much of `title` as fits.
fn title_line(title: &str, time: &str, columns: usize) -> String {
    let left = columns.saturating_sub(time.width() + 2);
    if left == 0 {
        return Frame::new(title, columns, 1).lines(None).concat();
    }
    let title = Frame::new(title, left, 1).lines(None).concat();
    // Color codes from the closure's source take no space.
    let padding = left - nu_utils::strip_ansi_unlikely(&title).width() + 2;
    format!("{title}{:padding$}{time}", "")
}

/// One screen of output, cut to the size of the terminal.
struct Frame {
    /// Always as many lines as the screen has, so that drawing them clears the previous frame.
    lines: Vec<Line>,
}

#[derive(Default)]
struct Line(Vec<Piece>);

enum Piece {
    /// An escape sequence that changes the style of the following text.
    Style(String),
    Text {
        text: String,
        column: usize,
    },
}

impl Frame {
    fn new(output: &str, columns: usize, rows: usize) -> Self {
        let mut open_styles = vec![];
        let mut lines: Vec<_> = output
            .lines()
            .take(rows)
            .map(|line| Line::new(line, columns, &mut open_styles))
            .collect();
        lines.resize_with(rows, Line::default);
        Self { lines }
    }

    /// The lines to write to the terminal, with everything that isn't in `old` highlighted.
    fn lines(&self, old: Option<&Frame>) -> Vec<String> {
        self.lines
            .iter()
            .enumerate()
            .map(|(row, line)| line.render(old.map(|old| old.lines.get(row))))
            .collect()
    }
}

impl Line {
    fn new(line: &str, columns: usize, open_styles: &mut Vec<String>) -> Self {
        let mut pieces: Vec<_> = open_styles.iter().cloned().map(Piece::Style).collect();
        let mut column = 0;
        let mut rest = line;
        while !rest.is_empty() {
            if let Some(len) = escape_len(rest) {
                let (escape, after) = rest.split_at(len);
                rest = after;
                // Anything but colors, such as moving the cursor, would destroy the screen.
                if escape.starts_with("\x1b[") && escape.ends_with('m') {
                    if matches!(escape, "\x1b[0m" | "\x1b[m") {
                        open_styles.clear();
                    } else {
                        if open_styles.len() == MAX_OPEN_STYLES {
                            open_styles.remove(0);
                        }
                        open_styles.push(escape.into());
                    }
                    pieces.push(Piece::Style(escape.into()));
                }
                continue;
            }

            let text_len = rest.find('\x1b').unwrap_or(rest.len());
            let (text, after) = rest.split_at(text_len);
            rest = after;
            for text in text.graphemes(true) {
                let (text, width) = match text {
                    "\t" => (" ", TAB_WIDTH - column % TAB_WIDTH),
                    // A progress bar writes its line again from the start.
                    "\r" => {
                        pieces.retain(|piece| matches!(piece, Piece::Style(_)));
                        column = 0;
                        continue;
                    }
                    text if text.chars().any(char::is_control) => continue,
                    text => (text, text.width()),
                };
                if column + width > columns {
                    // Keep reading for the styles that the next line takes over.
                    column = columns;
                    continue;
                }
                pieces.push(Piece::Text {
                    text: if text == " " {
                        " ".repeat(width)
                    } else {
                        text.into()
                    },
                    column,
                });
                column += width;
            }
        }
        Self(pieces)
    }

    /// `old` is `None` without highlighting, and `Some(None)` if there was no such line.
    fn render(&self, old: Option<Option<&Line>>) -> String {
        let old_text: Option<HashMap<usize, &str>> = old.map(|old| {
            old.into_iter()
                .flat_map(|line| &line.0)
                .filter_map(|piece| match piece {
                    Piece::Style(_) => None,
                    Piece::Text { text, column, .. } => Some((*column, text.as_str())),
                })
                .collect()
        });
        let mut line = String::new();
        for piece in &self.0 {
            match piece {
                Piece::Style(style) => line.push_str(style),
                Piece::Text { text, column, .. } => {
                    let changed = old_text.as_ref().is_some_and(|old| {
                        old.get(column).copied().unwrap_or(" ").trim_end() != text.trim_end()
                    });
                    if changed {
                        line.push_str("\x1b[7m");
                        line.push_str(text);
                        line.push_str("\x1b[27m");
                    } else {
                        line.push_str(text);
                    }
                }
            }
        }
        line
    }
}

/// The length of the escape sequence that `text` starts with.
fn escape_len(text: &str) -> Option<usize> {
    let after = text.strip_prefix('\x1b')?;
    let len = match after.chars().next() {
        // CSI, such as colors: ends with a letter or one of a few symbols.
        Some('[') => after[1..]
            .find(|c| matches!(c, '@'..='~'))
            .map(|end| 1 + end + 1),
        // OSC, such as links, and the other strings: end with BEL or `ESC \`.
        Some(']' | 'P' | 'X' | '^' | '_') => {
            let bel = after.find('\x07').map(|end| end + 1);
            let st = after.find("\x1b\\").map(|end| end + 2);
            bel.into_iter().chain(st).min()
        }
        // Such as `ESC ( B` from `tput sgr0`: intermediate bytes, then a final byte.
        Some(_) => {
            let rest = after.trim_start_matches(|c| matches!(c, ' '..='/'));
            rest.chars()
                .next()
                .map(|c| after.len() - rest.len() + c.len_utf8())
        }
        None => Some(0),
    };
    // Without an end, all of it belongs to the sequence.
    Some(1 + len.unwrap_or(after.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[test]
    fn binary_read_error_points_to_watch_time() {
        use nu_protocol::{ByteStream, Signals};

        // Fail during table's hex rendering, before the stream produces any bytes.
        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
        }

        let engine = crate::add_shell_command_context(EngineState::new());
        let head = Span::new(1, 11);
        let stream = ByteStream::read(
            FailingReader,
            Span::new(14, 22),
            Signals::empty(),
            ByteStreamType::Binary,
        );
        let data = PipelineData::byte_stream(stream, None);
        let mut stack = Stack::new();
        stack.set_cwd(std::env::current_dir().unwrap()).unwrap();
        let error = to_text(&engine, &mut stack, data, head).unwrap_err();
        assert!(
            matches!(error, ShellError::Io(ref err) if err.span == head),
            "{error:?}"
        );
    }

    fn render(output: &str, columns: usize, rows: usize) -> Vec<String> {
        Frame::new(output, columns, rows).lines(None)
    }

    #[rstest]
    #[case::fills_the_screen("a", &["a", ""])]
    #[case::cuts_lines_and_rows("abcdef\nb\nc", &["abcd", "b"])]
    #[case::wide_characters_do_not_overlap_the_edge("abc漢", &["abc", ""])]
    #[case::wide_characters("漢字漢", &["漢字", ""])]
    #[case::tabs("a\tb", &["a", ""])]
    #[case::carriage_return("10%\r20%", &["20%", ""])]
    #[case::windows_line_ending("a\r\nb", &["a", "b"])]
    #[case::colors_do_not_count("\x1b[31mabcd\x1b[0m", &["\x1b[31mabcd\x1b[0m", ""])]
    #[case::colors_after_the_edge("\x1b[31mabcdef\x1b[0m", &["\x1b[31mabcd\x1b[0m", ""])]
    #[case::colors_of_the_line_above("\x1b[31ma\nb", &["\x1b[31ma", "\x1b[31mb"])]
    #[case::cursor_movement_is_removed("a\x1b[2Jb\x1b[10;10Hc", &["abc", ""])]
    #[case::links_are_removed("\x1b]8;;file:///x\x1b\\ab\x1b]8;;\x07c", &["abc", ""])]
    #[case::charset_and_dcs("a\x1b(Bb\x1bPq\x1b\\c", &["abc", ""])]
    #[case::unfinished_escape("ab\x1b[", &["ab", ""])]
    fn frame_fits(#[case] output: &str, #[case] expected: &[&str]) {
        assert_eq!(render(output, 4, 2), expected);
    }

    #[test]
    fn tabs_align_to_columns() {
        assert_eq!(render("a\tb\tc", 20, 1), ["a       b       c"]);
    }

    #[rstest]
    #[case::same("abc", "abc", "abc")]
    #[case::one_character("10%", "15%", "1\x1b[7m5\x1b[27m%")]
    #[case::longer("ab", "abc", "ab\x1b[7mc\x1b[27m")]
    #[case::text_became_a_space("abc", "a c", "a\x1b[7m \x1b[27mc")]
    #[case::only_the_color("a", "\x1b[31ma", "\x1b[31ma")]
    #[case::new_line_with_spaces("", " a", " \x1b[7ma\x1b[27m")]
    fn highlights_differences(#[case] old: &str, #[case] new: &str, #[case] expected: &str) {
        let old = Frame::new(old, 10, 1);
        assert_eq!(Frame::new(new, 10, 1).lines(Some(&old)), [expected]);
    }

    #[rstest]
    #[case::enough_space(23, "Every 2sec: ls    12:00")]
    #[case::cut(12, "Every  12:00")]
    #[case::no_space_for_the_time(6, "Every ")]
    fn title_fits(#[case] columns: usize, #[case] expected: &str) {
        let title = title_line("Every 2sec: ls", "12:00", columns);
        assert_eq!(title.trim_end(), expected.trim_end());
    }

    #[test]
    fn title_colors_take_no_space() {
        assert_eq!(
            title_line("\x1b[31mabcdef", "12:00", 10),
            "\x1b[31mabc  12:00"
        );
    }

    #[rstest]
    #[case("{ ls }", "ls")]
    #[case("{\n  ls\n  | first\n}", "ls | first")]
    #[case("$c", "$c")]
    fn source_on_one_line(#[case] source: &str, #[case] expected: &str) {
        assert_eq!(closure_source(source), expected);
    }
}
