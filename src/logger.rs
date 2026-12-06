use log::{Level, LevelFilter};
use nu_protocol::ShellError;
use nu_protocol::shell_error::generic::GenericError;
use simplelog::{
    Color, ColorChoice, ConfigBuilder, LevelPadding, TermLogger, TerminalMode, WriteLogger,
    format_description,
};

use std::{fs::File, path::Path, str::FromStr};

#[derive(Debug)]
pub enum LogTarget {
    Stdout,
    Stderr,
    Mixed,
    File,
}

impl From<&str> for LogTarget {
    fn from(s: &str) -> Self {
        match s {
            "stdout" => Self::Stdout,
            "mixed" => Self::Mixed,
            "file" => Self::File,
            _ => Self::Stderr,
        }
    }
}

/// Resolved output destination for the global logger.
#[derive(Debug)]
enum LoggerSink {
    Term {
        mode: TerminalMode,
        fallback_from_file: bool,
    },
    File(File),
}

impl LoggerSink {
    /// Resolve the configured log target into a terminal mode or open file,
    /// falling back to stderr if file creation fails.
    fn resolve(target: LogTarget, custom_file: Option<&str>) -> Result<Self, ShellError> {
        match target {
            LogTarget::Stdout => Ok(Self::Term {
                mode: TerminalMode::Stdout,
                fallback_from_file: false,
            }),
            LogTarget::Stderr => Ok(Self::Term {
                mode: TerminalMode::Stderr,
                fallback_from_file: false,
            }),
            LogTarget::Mixed => Ok(Self::Term {
                mode: TerminalMode::Mixed,
                fallback_from_file: false,
            }),
            LogTarget::File => {
                // The configuration routine should already have enforced that a file path exists whenever the target is `File`.
                // But we should double-check and turn a missing path into an error rather than panic.
                let Some(file_path) = custom_file else {
                    return Err(ShellError::Generic(GenericError::new_internal(
                        "logger misconfigured",
                        "log target is file but no path was provided",
                    )));
                };

                match File::create(Path::new(file_path)) {
                    Ok(file) => Ok(Self::File(file)),
                    // Fall back to TermLogger on stderr if WriteLogger cannot create the file.
                    Err(_) => Ok(Self::Term {
                        mode: TerminalMode::Stderr,
                        fallback_from_file: true,
                    }),
                }
            }
        }
    }

    /// Return `true` when this sink writes directly to a terminal.
    fn is_terminal(&self) -> bool {
        matches!(self, Self::Term { .. })
    }
}

/// Initialize the global logger and return `true` iff a terminal logger (`TermLogger`)
/// was installed (writing directly to stdout/stderr).
pub fn logger(
    f: impl FnOnce(&mut ConfigBuilder) -> Result<(LevelFilter, LogTarget, Option<String>), ShellError>,
) -> Result<bool, ShellError> {
    let mut builder = ConfigBuilder::new();
    let (level, target, custom_file) = f(&mut builder)?;

    let config = builder.build();
    let sink = LoggerSink::resolve(target, custom_file.as_deref())?;
    let is_terminal = sink.is_terminal();

    let installed = match sink {
        LoggerSink::Term {
            mode,
            fallback_from_file,
        } => {
            let res = TermLogger::init(level, config, mode, ColorChoice::Auto);
            if res.is_ok() && fallback_from_file {
                log::warn!("failed to init WriteLogger, use TermLogger instead");
            }
            res.is_ok()
        }
        LoggerSink::File(file) => WriteLogger::init(level, config, file).is_ok(),
    };

    Ok(installed && is_terminal)
}

pub struct Filters {
    pub include: Option<Vec<String>>,
    pub exclude: Option<Vec<String>>,
}

pub fn configure(
    level: &str,
    target: &str,
    custom_file: Option<&str>,
    filters: Filters,
    builder: &mut ConfigBuilder,
) -> Result<(LevelFilter, LogTarget, Option<String>), ShellError> {
    let is_perf = level == "perf";
    let level_filter = if is_perf {
        LevelFilter::Info
    } else {
        match Level::from_str(level) {
            Ok(l) => l.to_level_filter(),
            Err(_) => LevelFilter::Info,
        }
    };

    // Add allowed module filter
    // "perf" is a pseudo-level: it maps to LevelFilter::Info (where the perf! macro
    // logs) but restricts the module target to "nu::perf" so only perf! output is shown.
    // User-specified --log-include filters stack on top of this restriction.
    if is_perf {
        builder.add_filter_allow_str("nu::perf");
    }
    if let Some(include) = filters.include {
        for filter in include {
            builder.add_filter_allow(filter);
        }
    } else if !is_perf {
        builder.add_filter_allow_str("nu");
    }

    // Add ignored module filter
    if let Some(exclude) = filters.exclude {
        for filter in exclude {
            builder.add_filter_ignore(filter);
        }
    }

    // Set level padding
    builder.set_level_padding(LevelPadding::Right);

    // Custom time format
    builder.set_time_format_custom(format_description!(
        "[year]-[month]-[day] [hour repr:12]:[minute]:[second].[subsecond digits:3] [period]"
    ));

    // Show module path
    builder.set_target_level(LevelFilter::Error);

    // Don't show thread id
    builder.set_thread_level(LevelFilter::Off);

    let log_target = LogTarget::from(target);

    // Require an explicit log file when the target is "file".
    if let LogTarget::File = log_target {
        if custom_file.is_none() {
            return Err(ShellError::Generic(GenericError::new_internal(
                "missing log file",
                "--log-target file requires --log-file",
            )));
        }
    } else if custom_file.is_some() {
        // If the target isn't file, providing a custom log file makes no sense.
        return Err(ShellError::Generic(GenericError::new_internal(
            "log file without file target",
            "--log-file requires --log-target file",
        )));
    }

    // Only TermLogger supports color output
    if let LogTarget::Stdout | LogTarget::Stderr | LogTarget::Mixed = log_target {
        Level::iter().for_each(|level| set_colored_level(builder, level));
    }

    Ok((level_filter, log_target, custom_file.map(|s| s.to_string())))
}

fn set_colored_level(builder: &mut ConfigBuilder, level: Level) {
    let color = match level {
        Level::Trace => Color::Magenta,
        Level::Debug => Color::Blue,
        Level::Info => Color::Green,
        Level::Warn => Color::Yellow,
        Level::Error => Color::Red,
    };

    builder.set_level_color(level, Some(color));
}

#[cfg(test)]
mod tests {
    use super::*;
    use simplelog::ConfigBuilder;

    #[test]
    fn configure_requires_log_file_when_target_file() {
        let mut builder = ConfigBuilder::new();
        let filters = Filters {
            include: None,
            exclude: None,
        };
        let err = configure("info", "file", None, filters, &mut builder).unwrap_err();
        assert!(
            err.to_string().contains("requires --log-file")
                || err.to_string().contains("missing log file")
        );
    }

    #[test]
    fn configure_rejects_log_file_without_file_target() {
        let mut builder = ConfigBuilder::new();
        let filters = Filters {
            include: None,
            exclude: None,
        };
        let err = configure("info", "stderr", Some("/tmp/foo"), filters, &mut builder).unwrap_err();
        assert!(
            err.to_string().contains("requires --log-target file")
                || err.to_string().contains("log file without file target")
        );
    }

    #[test]
    fn configure_accepts_file_target_when_log_file_provided() {
        let mut builder = ConfigBuilder::new();
        let filters = Filters {
            include: None,
            exclude: None,
        };
        let res = configure("info", "file", Some("/tmp/foo"), filters, &mut builder);
        assert!(res.is_ok());
    }

    #[test]
    fn resolve_sink_terminal_targets_are_terminal() {
        for (target, expected_mode) in [
            (LogTarget::Stdout, TerminalMode::Stdout),
            (LogTarget::Stderr, TerminalMode::Stderr),
            (LogTarget::Mixed, TerminalMode::Mixed),
        ] {
            let sink = LoggerSink::resolve(target, None).expect("terminal target resolves");
            assert!(sink.is_terminal());
            match (sink, expected_mode) {
                (
                    LoggerSink::Term {
                        mode: TerminalMode::Stdout,
                        fallback_from_file: false,
                    },
                    TerminalMode::Stdout,
                )
                | (
                    LoggerSink::Term {
                        mode: TerminalMode::Stderr,
                        fallback_from_file: false,
                    },
                    TerminalMode::Stderr,
                )
                | (
                    LoggerSink::Term {
                        mode: TerminalMode::Mixed,
                        fallback_from_file: false,
                    },
                    TerminalMode::Mixed,
                ) => {}
                (other, mode) => panic!("unexpected sink {other:?} for {mode:?}"),
            }
        }
    }

    #[test]
    fn resolve_sink_file_target_uses_file_when_writable() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let log_path = dir.path().join("nu.log");
        let log_path_str = log_path.to_str().expect("temp path is utf-8");

        let sink =
            LoggerSink::resolve(LogTarget::File, Some(log_path_str)).expect("file target resolves");
        assert!(!sink.is_terminal());
        assert!(matches!(sink, LoggerSink::File(_)));
        drop(sink);
        assert!(log_path.exists());
    }

    #[test]
    fn resolve_sink_file_target_falls_back_to_stderr_terminal_when_unwritable() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let unwritable = dir.path().join("missing-parent").join("nu.log");
        let unwritable_str = unwritable.to_str().expect("temp path is utf-8");

        let sink = LoggerSink::resolve(LogTarget::File, Some(unwritable_str))
            .expect("unwritable file target falls back to stderr terminal");
        assert!(sink.is_terminal());
        assert!(matches!(
            sink,
            LoggerSink::Term {
                mode: TerminalMode::Stderr,
                fallback_from_file: true,
            }
        ));
    }

    #[test]
    fn resolve_sink_file_target_errors_when_path_missing() {
        let err = LoggerSink::resolve(LogTarget::File, None).unwrap_err();
        assert!(err.to_string().contains("logger misconfigured"));
    }
}
