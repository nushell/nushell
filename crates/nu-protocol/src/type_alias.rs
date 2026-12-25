use crate::{Span, SyntaxShape, TypeReference};

/// A named type annotation defined with `type Name = <type>`.
///
/// [`TypeAlias::shape`] is the shape the right-hand side parses to when written in place of the
/// name, so an alias behaves exactly like its expansion. A parameter annotation keeps the shape,
/// as it does a written one: a parameter's type is a shape, and the shape decides how its
/// argument is parsed and completed (`path` and `directory` expand `~`, `string` doesn't). Every
/// other annotation (`let`, `mut`, `const`, input/output types) converts it with
/// [`SyntaxShape::to_type`], as it does a written type. Storing a [`Type`](crate::Type) instead
/// would lose `path`, `directory` and `external_arg`, which `to_type` turns into `string` and
/// `any`.
///
/// An alias written in the completion language (`type ssh-target = [user: string "@" host]`,
/// `type expr = [a] | [b]`, `type pid = int@procs.pid`) stores that structure directly in
/// [`TypeAlias::shape`] using [`SyntaxShape::Sequence`], [`SyntaxShape::WithCompletion`], and
/// [`SyntaxShape::TypeRef`]. Every `type` in a block is predeclared by id so sequences may refer
/// to each other in any order and recursively.
#[derive(Debug, Clone)]
pub struct TypeAlias {
    pub name: String,
    /// Doc comment attached to the `type` declaration, if any.
    pub description: String,
    /// The right-hand side, parsed as it would be in a parameter annotation.
    pub shape: SyntaxShape,
    /// The `type`s the right-hand side names, where it names them.
    pub types: Vec<TypeReference>,
    /// The whole `type` statement.
    pub span: Span,
}
impl TypeAlias {
    /// Define a type alias.
    pub fn new(name: impl Into<String>, shape: SyntaxShape, span: Span) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            shape,
            types: Vec::new(),
            span,
        }
    }

    /// Attach a doc-comment description to this type alias.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }
}
