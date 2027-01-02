#![allow(unused_assignments)]
use crate::{ParseError, Span};
use miette::Diagnostic;
use std::hash::Hash;
use thiserror::Error;

use crate::{ReportMode, Reportable};

#[derive(Clone, Debug, Error, Diagnostic)]
#[diagnostic(severity(Warning))]
pub enum ParseWarning {
    /// A parse-time deprecation. Indicates that something will be removed in a future release.
    ///
    /// Use [`ShellWarning::Deprecated`](crate::ShellWarning::Deprecated) if this is a deprecation
    /// which is only detectable at run-time.
    #[error("{dep_type} deprecated.")]
    #[diagnostic(code(nu::parser::deprecated))]
    Deprecated {
        dep_type: String,
        label: String,
        #[label("{label}")]
        span: Span,
        #[help]
        help: Option<String>,
        report_mode: ReportMode,
    },
    /// A parse error in the code of an `@example`. An example is documentation, so its errors
    /// don't stop its command from loading. `nu-check` still fails on them.
    ///
    /// Build it with [`ParseWarning::invalid_example`].
    #[error("Example has an error: {error}")]
    #[diagnostic(code(nu::parser::invalid_example))]
    InvalidExample {
        #[label("{label}")]
        span: Span,
        label: String,
        #[help]
        help: String,
        /// The error itself, which `nu-check` reports as an error.
        error: Box<ParseError>,
    },
    /// A range written with number literals that counts down: one whose step counts down, like
    /// `5..4..1`, which is an error when it runs, or one whose end is below its start, like
    /// `10..1`, which counts nothing. Ranges count up, so code written when ranges could count
    /// down gets this warning when it's parsed.
    #[error("Ranges count up")]
    #[diagnostic(code(nu::parser::range_counts_up))]
    RangeCountsDown {
        #[label("{label}")]
        span: Span,
        label: String,
        #[help]
        help: String,
    },
    /// A `match` pattern that is a range without a start, like `..0`. A missing start is 0, so
    /// the pattern matches no number below 0. Code written when such a pattern matched every
    /// number up to its end gets this warning when it's parsed.
    #[error("Range pattern starts at 0")]
    #[diagnostic(
        code(nu::parser::range_pattern_without_start),
        help(
            "A range without a start starts at 0. To match every number up to the end, use a \
             guard, like `$n if $n <= 5`."
        )
    )]
    RangePatternWithoutStart {
        #[label("this pattern matches no number below 0")]
        span: Span,
    },
    /// Something after a pipe that can't use its input, like `5 | 3` or `$list | ls`. The input
    /// is dropped without being read, which is hardly ever what was meant.
    #[error("Pipeline input is ignored")]
    #[diagnostic(code(nu::parser::ignored_pipeline_input))]
    IgnoredPipelineInput {
        #[label("{label}")]
        span: Span,
        label: String,
        #[help]
        help: String,
    },
    /// The first command of a block needs the input of the block, but `$in` in a later statement
    /// takes it, like in `{ let x = str length; $in }`.
    #[error("Command gets no input")]
    #[diagnostic(code(nu::parser::input_taken_by_in))]
    InputTakenByIn {
        #[label("`$in` in a later statement takes the input, so `{name}` gets none")]
        span: Span,
        name: String,
        #[help]
        help: String,
    },
    /// Syntax of other shells in the arguments of an external command, like `^cmd > file`. The
    /// command gets it as text.
    #[error("Syntax of another shell")]
    #[diagnostic(code(nu::parser::other_shell_syntax))]
    OtherShellSyntax {
        #[label("{label}")]
        span: Span,
        label: String,
        #[help]
        help: String,
    },
}

impl ParseWarning {
    /// Turn `error`, found in the code of an `@example`, into a warning. It keeps the error's
    /// span, label and help, so it reads like the error itself.
    pub fn invalid_example(error: ParseError) -> Self {
        let label = error
            .labels()
            .and_then(|mut labels| labels.next())
            .and_then(|label| label.label().map(str::to_string))
            .unwrap_or_default();
        let note = "Examples don't stop loading, but `nu-check` fails on them. A correct example \
            can end up here if it uses a name only the module's parent gives, like `mymod sub` \
            in a submodule.";
        let help = match error.help() {
            Some(help) => format!("{help}\n{note}"),
            None => note.to_string(),
        };

        ParseWarning::InvalidExample {
            span: error.span(),
            label,
            help,
            error: Box::new(error),
        }
    }

    pub fn span(&self) -> Span {
        match self {
            ParseWarning::Deprecated { span, .. }
            | ParseWarning::InvalidExample { span, .. }
            | ParseWarning::RangeCountsDown { span, .. }
            | ParseWarning::RangePatternWithoutStart { span }
            | ParseWarning::IgnoredPipelineInput { span, .. }
            | ParseWarning::InputTakenByIn { span, .. }
            | ParseWarning::OtherShellSyntax { span, .. } => *span,
        }
    }
}

impl Reportable for ParseWarning {
    fn report_mode(&self) -> ReportMode {
        match self {
            ParseWarning::Deprecated { report_mode, .. } => *report_mode,
            // A module that hasn't changed isn't parsed again, so this comes up once per edit.
            ParseWarning::InvalidExample { .. } => ReportMode::EveryUse,
            // Each literal or pipeline is its own warning, reported whenever its code is parsed.
            ParseWarning::RangeCountsDown { .. }
            | ParseWarning::RangePatternWithoutStart { .. }
            | ParseWarning::IgnoredPipelineInput { .. }
            | ParseWarning::InputTakenByIn { .. }
            | ParseWarning::OtherShellSyntax { .. } => ReportMode::EveryUse,
        }
    }
}

// To keep track of reported warnings
impl Hash for ParseWarning {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match self {
            ParseWarning::Deprecated {
                dep_type, label, ..
            } => {
                dep_type.hash(state);
                label.hash(state);
            }
            ParseWarning::InvalidExample { span, label, .. }
            | ParseWarning::RangeCountsDown { span, label, .. }
            | ParseWarning::IgnoredPipelineInput { span, label, .. }
            | ParseWarning::OtherShellSyntax { span, label, .. } => {
                span.start.hash(state);
                span.end.hash(state);
                label.hash(state);
            }
            ParseWarning::RangePatternWithoutStart { span }
            | ParseWarning::InputTakenByIn { span, .. } => {
                span.start.hash(state);
                span.end.hash(state);
            }
        }
    }
}
