use serde::{Deserialize, Serialize};

use super::{
    AttributeBlock, Call, CellPath, Expression, ExternalArgument, FullCellPath, Keyword, MatchArm,
    MatchPattern, Operator, Range, Table, ValueWithUnit,
};
use crate::{
    BlockId, ModuleId, OutDest, Signature, Span, TypeAliasId, VarId, ast::ImportPattern,
    engine::StateWorkingSet,
};

/// An [`Expression`] AST node
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Expr {
    AttributeBlock(AttributeBlock),
    Bool(bool),
    Int(i64),
    Float(f64),
    Binary(Vec<u8>),
    Range(Box<Range>),
    Var(VarId),
    VarDecl(VarId),
    /// A destructuring pattern that declares variables, as in `let {$name} = $record`.
    Pattern(Box<MatchPattern>),
    /// The left side of a destructuring assignment, as in `[$a, $b] = [$b, $a]`: a pattern whose
    /// variables are existing `mut` variables, which it assigns rather than declares.
    AssignmentPattern(Box<MatchPattern>),
    Call(Box<Call>),
    ExternalCall(Box<Expression>, Box<[ExternalArgument]>), // head, args
    Operator(Operator),
    RowCondition(BlockId),
    UnaryNot(Box<Expression>),
    /// Negation of a number, duration or filesize, written `-$x` or `-(expr)`.
    UnaryMinus(Box<Expression>),
    BinaryOp(Box<Expression>, Box<Expression>, Box<Expression>), //lhs, op, rhs
    Collect(VarId, Box<Expression>),
    Subexpression(BlockId),
    Block(BlockId),
    Closure(BlockId),
    MatchBlock(Vec<MatchArm>),
    List(Vec<ListItem>),
    Table(Table),
    Record(Vec<RecordItem>),
    Keyword(Box<Keyword>),
    ValueWithUnit(Box<ValueWithUnit>),
    DateTime(crate::DateTime),
    /// The boolean is `true` if the string is quoted.
    Filepath(String, bool),
    /// The boolean is `true` if the string is quoted.
    Directory(String, bool),
    /// The boolean is `true` if the string is quoted.
    GlobPattern(String, bool),
    String(String),
    RawString(String),
    CellPath(CellPath),
    FullCellPath(Box<FullCellPath>),
    ImportPattern(Box<ImportPattern>),
    Overlay(Option<ModuleId>),
    Signature(Box<Signature>),
    /// An `extern` declaration's signature and completion-language AST as written on the call,
    /// shared with the command it declares.
    ExternSignature(std::sync::Arc<crate::ExternDecl>),
    /// The right-hand side of a `type Name = <type>` statement, pointing directly to the alias.
    TypeAlias(TypeAliasId),
    StringInterpolation(Vec<Expression>),
    /// The boolean is `true` if the string is quoted.
    GlobInterpolation(Vec<Expression>, bool),
    Nothing,
    Garbage,
}

// This is to document/enforce the size of `Expr` in bytes.
// We should try to avoid increasing the size of `Expr`,
// and PRs that do so will have to change the number below so that it's noted in review.
const _: () = assert!(std::mem::size_of::<Expr>() <= 40);

impl Expr {
    /// Returns a user-friendly description of the expression variant.
    ///
    /// This is used in error messages to avoid exposing internal Rust type names
    /// (e.g. "FullCellPath") to users.
    pub fn description(&self) -> &str {
        match self {
            Expr::AttributeBlock(_) => "an attribute block",
            Expr::Bool(_) => "a boolean",
            Expr::Int(_) => "an integer",
            Expr::Float(_) => "a float",
            Expr::Binary(_) => "a binary value",
            Expr::Range(_) => "a range",
            Expr::Var(_) => "a variable",
            Expr::VarDecl(_) => "a variable declaration",
            Expr::Pattern(_) => "a destructuring pattern",
            Expr::AssignmentPattern(_) => "a destructuring assignment",
            Expr::Call(_) => "a command call",
            Expr::ExternalCall(_, _) => "an external command call",
            Expr::Operator(_) => "an operator",
            Expr::RowCondition(_) => "a row condition",
            Expr::UnaryNot(_) => "a negation",
            Expr::UnaryMinus(_) => "a numeric negation",
            Expr::BinaryOp(_, _, _) => "a binary operation",
            Expr::Collect(_, _) => "a collect expression",
            Expr::Subexpression(_) => "a subexpression",
            Expr::Block(_) => "a block",
            Expr::Closure(_) => "a closure",
            Expr::MatchBlock(_) => "a match block",
            Expr::List(_) => "a list",
            Expr::Table(_) => "a table",
            Expr::Record(_) => "a record",
            Expr::Keyword(_) => "a keyword",
            Expr::ValueWithUnit(_) => "a value with unit",
            Expr::DateTime(_) => "a datetime",
            Expr::Filepath(_, _) => "a filepath",
            Expr::Directory(_, _) => "a directory",
            Expr::GlobPattern(_, _) => "a glob pattern",
            Expr::String(_) => "a string",
            Expr::RawString(_) => "a raw string",
            Expr::CellPath(_) => "a cell path",
            Expr::FullCellPath(_) => "a cell path expression",
            Expr::ImportPattern(_) => "an import pattern",
            Expr::Overlay(_) => "an overlay",
            Expr::Signature(_) | Expr::ExternSignature(_) => "a signature",
            Expr::TypeAlias(_) => "a type alias",
            Expr::StringInterpolation(_) => "a string interpolation",
            Expr::GlobInterpolation(_, _) => "a glob interpolation",
            Expr::Nothing => "a nothing",
            Expr::Garbage => "a garbage expression",
        }
    }

    pub fn pipe_redirection(
        &self,
        working_set: &StateWorkingSet,
    ) -> (Option<OutDest>, Option<OutDest>) {
        match self {
            Expr::AttributeBlock(ab) => ab.item.expr.pipe_redirection(working_set),
            Expr::Call(call) => working_set.get_decl(call.decl_id).pipe_redirection(),
            Expr::Collect(_, expr) => {
                // A collect expression always has default redirection, it's just going to collect
                // stdout unless another type of redirection is specified. A command that reads
                // the output as text (`^cmd $in`) still gets it as text.
                match expr.expr.pipe_redirection(working_set) {
                    (Some(OutDest::PipeRaw), _) => (Some(OutDest::PipeRaw), None),
                    _ => (None, None),
                }
            },
            Expr::Subexpression(block_id) | Expr::Block(block_id) => working_set
                .get_block(*block_id)
                .pipe_redirection(working_set),
            Expr::FullCellPath(cell_path) => cell_path.head.expr.pipe_redirection(working_set),
            Expr::Bool(_)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Binary(_)
            | Expr::Range(_)
            | Expr::Var(_)
            | Expr::UnaryNot(_)
            | Expr::UnaryMinus(_)
            | Expr::BinaryOp(_, _, _)
            | Expr::Closure(_) // piping into a closure value, not into a closure call
            | Expr::List(_)
            | Expr::Table(_)
            | Expr::Record(_)
            | Expr::ValueWithUnit(_)
            | Expr::DateTime(_)
            | Expr::String(_)
            | Expr::RawString(_)
            | Expr::CellPath(_)
            | Expr::StringInterpolation(_)
            | Expr::GlobInterpolation(_, _)
            | Expr::Nothing => {
                // These expressions do not use the output of the pipeline in any meaningful way,
                // but we still need to use the pipeline output, so the previous command
                // can be stopped with SIGPIPE(in unix).
                (None, None)
            }
            Expr::VarDecl(_)
            | Expr::Pattern(_)
            | Expr::AssignmentPattern(_)
            | Expr::Operator(_)
            | Expr::Filepath(_, _)
            | Expr::Directory(_, _)
            | Expr::GlobPattern(_, _)
            | Expr::ImportPattern(_)
            | Expr::Overlay(_)
            | Expr::Signature(_)
            | Expr::ExternSignature(_)
            | Expr::TypeAlias(_)
            | Expr::Garbage => {
                // These should be impossible to pipe to,
                // but even it is, the pipeline output is not used in any way.
                (Some(OutDest::Null), None)
            }
            Expr::RowCondition(_) | Expr::MatchBlock(_) => {
                // These should be impossible to pipe to,
                // but if they are, then the pipeline output could be used.
                (None, None)
            }
            Expr::ExternalCall(_, _) => {
                // An external command reads its input as text
                (Some(OutDest::PipeRaw), None)
            }
            Expr::Keyword(_) => {
                // Not sure about this; let's return no redirection override for now.
                (None, None)
            }
        }
    }
}

/// Expressions permitted inside a record expression/literal
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RecordItem {
    /// A key: val mapping
    Pair(Expression, Expression),
    /// Span for the "..." and the expression that's being spread
    Spread(Span, Expression),
}

/// Expressions permitted inside a list expression/literal
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ListItem {
    /// A normal expression
    Item(Expression),
    /// Span for the "..." and the expression that's being spread
    Spread(Span, Expression),
}

impl ListItem {
    pub fn expr(&self) -> &Expression {
        let (ListItem::Item(expr) | ListItem::Spread(_, expr)) = self;
        expr
    }

    pub fn expr_mut(&mut self) -> &mut Expression {
        let (ListItem::Item(expr) | ListItem::Spread(_, expr)) = self;
        expr
    }
}
