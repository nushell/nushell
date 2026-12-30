use nu_engine::command_prelude::*;
use nu_protocol::shell_error::generic::GenericError;
use nu_system::build_kill_command;
use std::process::Stdio;

#[derive(Clone)]
pub struct Kill;

impl Command for Kill {
    fn name(&self) -> &str {
        "kill"
    }

    fn description(&self) -> &str {
        "Kill a process using its process ID."
    }

    fn signature(&self) -> Signature {
        let signature = Signature::build("kill")
            .input_output_types(vec![(Type::Nothing, Type::Any)])
            .allow_variants_without_examples(true)
            .param(Parameter::Rest(
                PositionalArg::new("pid", SyntaxShape::Int)
                    .desc("Process ids of processes that are to be killed.")
                    .completion(Completion::Builtin(BuiltinCompletion::Process)),
            ))
            .switch("force", "Forcefully kill the process.", Some('f'))
            .switch("quiet", "Won't print anything to the console.", Some('q'))
            .category(Category::Platform);

        if cfg!(windows) {
            return signature;
        }

        signature.named(
            "signal",
            SyntaxShape::Int,
            "Signal decimal number to be sent instead of the default 15 (unsupported on Windows).",
            Some('s'),
        )
    }

    fn search_terms(&self) -> Vec<&str> {
        vec!["stop", "end", "close", "taskkill"]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let pids: Vec<Spanned<i64>> = call.rest(engine_state, stack, 0)?;
        let force: bool = call.has_flag(engine_state, stack, "force")?;
        let signal: Option<Spanned<i64>> = call.get_flag(engine_state, stack, "signal")?;
        let quiet: bool = call.has_flag(engine_state, stack, "quiet")?;

        if cfg!(unix)
            && signal.is_none()
            && let Some((span, signal_number)) = pids.iter().find_map(|pid| {
                inferred_signal_number(engine_state.get_span_contents(pid.span), pid.item)
                    .map(|signal_number| (pid.span, signal_number))
            })
        {
            return Err(ShellError::IncorrectValue {
                msg: format!(
                    "negative pid shorthand is not supported; use `kill -s {signal_number} <pid>`"
                ),
                val_span: span,
                call_span: call.head,
            });
        }

        if pids.is_empty() {
            return Err(ShellError::MissingParameter {
                param_name: "pid".to_string(),
                span: call.arguments_span(),
            });
        }

        if cfg!(unix)
            && let (
                true,
                Some(Spanned {
                    item: _,
                    span: signal_span,
                }),
            ) = (force, signal)
        {
            return Err(ShellError::IncompatibleParameters {
                left_message: "force".to_string(),
                left_span: call
                    .get_flag_span(stack, "force")
                    .expect("Had flag force, but didn't have span for flag"),
                right_message: "signal".to_string(),
                right_span: Span::merge(
                    call.get_flag_span(stack, "signal")
                        .expect("Had flag signal, but didn't have span for flag"),
                    signal_span,
                ),
            });
        };

        let mut cmd = build_kill_command(
            force,
            pids.iter().copied().map(|spanned| spanned.item),
            signal.map(|spanned| spanned.item as u32),
        );

        // pipe everything to null
        if quiet {
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
        }

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // A console of its own makes taskkill write in the OEM code page that
            // `decode_system_output` expects, whatever code page `chcp` set.
            cmd.creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
        }

        let output = cmd.output().map_err(|e| {
            ShellError::Generic(GenericError::new(
                "failed to execute shell command",
                e.to_string(),
                call.head,
            ))
        })?;

        if !quiet && !output.status.success() {
            return Err(ShellError::Generic(GenericError::new(
                "process didn't terminate successfully",
                decode_system_output(&output.stderr).trim_end().to_owned(),
                call.head,
            )));
        }

        let mut output = decode_system_output(&output.stdout);

        output.truncate(output.trim_end().len());

        if output.is_empty() {
            Ok(Value::nothing(call.head).into_pipeline_data())
        } else {
            Ok(Value::string(output, call.head).into_pipeline_data())
        }
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Kill the pid using the most memory.",
                example: "ps | compact mem | sort-by mem | last | kill $in.pid",
                result: None,
            },
            Example {
                description: "Force kill a given pid.",
                example: "kill --force 12345",
                result: None,
            },
            #[cfg(not(target_os = "windows"))]
            Example {
                description: "Send INT signal.",
                example: "kill -s 2 12345",
                result: None,
            },
        ]
    }
}

fn inferred_signal_number(raw: &[u8], pid: i64) -> Option<u64> {
    if pid < 0 {
        return Some(pid.unsigned_abs());
    }

    let stripped = std::str::from_utf8(raw).ok()?.strip_prefix('-')?;

    if stripped.is_empty() || !stripped.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }

    stripped.parse().ok()
}

/// Decode a subprocess's output bytes into a string.
///
/// On Windows the bytes are first accepted as UTF-8; anything else is decoded
/// with the OEM code page (`CP_OEMCP`), the code page taskkill writes into when
/// started with `CREATE_NO_WINDOW`. On non-Windows platforms the bytes are
/// decoded as lossy UTF-8.
#[cfg(windows)]
fn decode_system_output(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }

    decode_windows_output(bytes, windows::Win32::Globalization::CP_OEMCP)
}

/// Decode Windows bytes with the given console code page (for example
/// `CP_OEMCP`), falling back to lossy UTF-8 if the conversion fails.
#[cfg(windows)]
fn decode_windows_output(bytes: &[u8], codepage: u32) -> String {
    use windows::Win32::Globalization::{MB_PRECOMPOSED, MultiByteToWideChar};

    let len = unsafe { MultiByteToWideChar(codepage, MB_PRECOMPOSED, bytes, None) };
    if len <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }

    let mut wide = vec![0u16; len as usize];
    let written = unsafe { MultiByteToWideChar(codepage, MB_PRECOMPOSED, bytes, Some(&mut wide)) };
    if written <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }

    wide.truncate(written as usize);
    String::from_utf16_lossy(&wide)
}

/// Decode a subprocess's output bytes into a string using lossy UTF-8.
#[cfg(not(windows))]
fn decode_system_output(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn examples_work_as_expected() -> nu_test_support::Result {
        nu_test_support::test().examples(Kill)
    }

    #[test]
    fn inferred_signal_number_detects_negative_pid_shorthand() {
        assert_eq!(inferred_signal_number(b"-0", 0), Some(0));
        assert_eq!(inferred_signal_number(b"-00", 0), Some(0));
        assert_eq!(inferred_signal_number(b"-9", -9), Some(9));
        assert_eq!(inferred_signal_number(b"0", 0), None);
        assert_eq!(inferred_signal_number(b"9", 9), None);
    }

    #[cfg(windows)]
    #[test]
    fn decodes_taskkill_output_in_oem_codepage() {
        // "成功" encoded as Shift-JIS (Windows code page 932)
        assert_eq!(
            decode_windows_output(&[0x90, 0xAC, 0x8C, 0xF7], 932),
            "成功"
        );
        assert_eq!(decode_system_output("成功".as_bytes()), "成功");
        assert_eq!(decode_system_output(b""), "");
    }
}
