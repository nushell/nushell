use std::sync::Arc;

use crate::Span;
use nu_completion::{Grammar, Spec};

/// The compiled payload of a completion export (`export complete` or `export syntax`).
#[derive(Debug, Clone)]
pub enum CompiledCompletion {
    /// A compiled command completion specification (`export complete ...`).
    Spec(Arc<Spec>),
    /// A compiled named micro-grammar (`export syntax ...`).
    Syntax(Arc<Grammar>),
}

/// What kind of completion export a declaration defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionExportKind {
    Spec,
    Syntax,
}

/// A compiled `export complete` or `export syntax` declaration stored in engine state.
#[derive(Debug, Clone)]
pub struct CompletionExport {
    /// Canonical lookup key: command path (e.g. `"git checkout"`) or syntax name (e.g. `"tmux.target"`).
    pub name: String,
    /// Span of the declaration in source.
    pub span: Span,
    /// The compiled specification or grammar.
    pub compiled: CompiledCompletion,
}

impl CompletionExport {
    pub fn kind(&self) -> CompletionExportKind {
        match &self.compiled {
            CompiledCompletion::Spec(_) => CompletionExportKind::Spec,
            CompiledCompletion::Syntax(_) => CompletionExportKind::Syntax,
        }
    }

    pub fn as_spec(&self) -> Option<&Arc<Spec>> {
        match &self.compiled {
            CompiledCompletion::Spec(spec) => Some(spec),
            CompiledCompletion::Syntax(_) => None,
        }
    }

    pub fn as_syntax(&self) -> Option<&Arc<Grammar>> {
        match &self.compiled {
            CompiledCompletion::Syntax(grammar) => Some(grammar),
            CompiledCompletion::Spec(_) => None,
        }
    }
}
