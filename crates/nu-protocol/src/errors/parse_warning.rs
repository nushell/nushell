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
            ParseWarning::Deprecated { span, .. } | ParseWarning::InvalidExample { span, .. } => {
                *span
            }
        }
    }
}

impl Reportable for ParseWarning {
    fn report_mode(&self) -> ReportMode {
        match self {
            ParseWarning::Deprecated { report_mode, .. } => *report_mode,
            // A module that hasn't changed isn't parsed again, so this comes up once per edit.
            ParseWarning::InvalidExample { .. } => ReportMode::EveryUse,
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
            ParseWarning::InvalidExample { span, label, .. } => {
                span.start.hash(state);
                span.end.hash(state);
                label.hash(state);
            }
        }
    }
}
