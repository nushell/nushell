//! Single-pass cursor analyzer over a parsed [`Block`] and [`StateWorkingSet`].
//!
//! [`analyze`] walks the AST once via [`nu_protocol::ast::path_at`], inspects surrounding source
//! bytes through [`walk_unquoted`] and [`Analyzer`] where needed (trailing spaces, unclosed quotes,
//! closure headers, `--`), and returns the [`CursorSite`] at the cursor with enclosing [`Frame`]s.

use crate::{
    Token, TokenContents, lex,
    lex::ending,
    literal::Quoted,
    parse_expressions::{is_env_shorthand, operator_from_bytes, parse_value},
    parse_literals::unescape_string,
};
use nu_completion::{Atom, script::Quoting};
use nu_protocol::{
    BlockId, Flag, IntoSpanned, ParseError, Signature, Span, Spanned, SyntaxShape,
    ast::{
        Argument, Attribute, AttributeBlock, Block, Call, Comparison, Expr, Expression,
        ExternalArgument, FlagRef, Operator, PathMember, Pipeline, PipelineRedirection, RecordItem,
        RedirectionTarget, Role, Slot, each_element, path_at,
    },
    engine::{CommandType, StateWorkingSet},
};
use std::ops::{ControlFlow, Range};

/// The analyzed syntactic position of the cursor in a parsed block.
#[derive(Debug, Clone)]
pub struct CursorSite<'a> {
    pub at: usize,
    pub replace: Span,
    pub prefix: String,
    pub wants: Wants<'a>,
    pub frames: Vec<Frame<'a>>,
    pub condition: Option<(&'a Call, usize)>,
}

/// A pipeline element the cursor is nested in: element `index` of pipeline `pipeline` of `block`.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub block: &'a Block,
    pub element: &'a Expression,
    pub pipeline: usize,
    pub index: usize,
}

/// Which commands the word at the cursor can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandScope {
    /// A command of any kind, or a program.
    All,
    /// A program: the word is written against a `^`.
    ExternalsOnly,
    /// A command that is built in: the word is after a `%`.
    BuiltinsOnly,
    /// A command and no program: the word goes on with a name of several words.
    InternalsOnly,
}

impl CommandScope {
    /// The commands the word after `sigil` can name.
    fn after(sigil: Option<u8>) -> Self {
        match sigil {
            Some(b'^') => Self::ExternalsOnly,
            Some(b'%') => Self::BuiltinsOnly,
            _ => Self::All,
        }
    }

    /// Whether a program is among them.
    pub fn externals(self) -> bool {
        self.names(&CommandType::External, false)
    }

    /// Whether a command of the type `of` is among them. A program that no `extern` is `declared`
    /// for is one of the type [`CommandType::External`].
    pub fn names(self, of: &CommandType, declared: bool) -> bool {
        match self {
            Self::All => true,
            Self::ExternalsOnly => *of == CommandType::External,
            Self::BuiltinsOnly => *of == CommandType::Builtin,
            Self::InternalsOnly => declared,
        }
    }
}

/// What syntactic construct the cursor is asking to complete.
#[derive(Debug, Clone)]
pub enum Wants<'a> {
    Command {
        scope: CommandScope,
    },
    /// An argument of `call`, in `slot`. `argument` is the index of the argument the cursor is
    /// in, or of the one that is put where it is.
    Call {
        call: &'a Call,
        slot: Slot<FlagRef<'a>>,
        argument: usize,
    },
    External {
        head: &'a Expression,
        args: &'a [ExternalArgument],
    },
    CellPath {
        head: &'a Expression,
        members: Vec<PathMember>,
        path: &'a Expression,
    },
    Variable,
    Operator {
        lhs: &'a Expression,
    },
    Operand {
        lhs: &'a Expression,
        op: Operator,
    },
    Connector {
        lhs: &'a Expression,
    },
    Unit {
        number: Span,
        lhs: &'a Expression,
    },
    RowCondition {
        block_id: BlockId,
    },
    RecordKey {
        existing: Vec<String>,
    },
    RecordValue {
        key: String,
    },
    Attribute,
    AttributableItem,
    Redirection,
    Path,
    Literal,
    /// Nothing: the cursor is in a comment.
    Comment,
    Spec(SpecPart),
}

/// What the cursor completes inside an `extern` body/route or `type` right-hand side, or where the
/// type of a variable or a parameter is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecPart {
    CompleterSource,
    CompleterColumn {
        source: String,
    },
    CompleterFilterKey {
        source: String,
    },
    CompleterFilterValue {
        source: String,
        key: String,
    },
    RouteFlag {
        parent: String,
    },
    /// A type, which in the grammar of a program can be one that only a word of it has.
    TypeName {
        of_word: bool,
    },
}

/// Steps through the bytes of `bytes` that are outside a quote, until `step` breaks. Whether
/// `bytes` ends inside a quote: a `"` string with its escapes, a `'` or `` ` `` string, or a raw
/// string `r#'...'#`.
fn walk_unquoted(bytes: &[u8], mut step: impl FnMut(usize, u8) -> ControlFlow<()>) -> bool {
    enum ActiveQuote {
        Plain(u8),
        Raw(usize),
    }
    let is_word_byte = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
    let (mut quote, mut escaped, mut i) = (None, false, 0usize);
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(ActiveQuote::Plain(q)) => {
                if escaped {
                    escaped = false;
                } else if q == b'"' && b == b'\\' {
                    escaped = true;
                } else if b == q {
                    quote = None;
                }
                i += 1;
            }
            Some(ActiveQuote::Raw(hashes)) => {
                let closes = b == b'\''
                    && bytes
                        .get(i + 1..i + 1 + hashes)
                        .is_some_and(|s| s.iter().all(|&c| c == b'#'));
                if closes {
                    quote = None;
                    i += 1 + hashes;
                } else {
                    i += 1;
                }
            }
            None => match b {
                b'"' | b'\'' | b'`' => {
                    quote = Some(ActiveQuote::Plain(b));
                    i += 1;
                }
                b'r' if (i == 0 || !is_word_byte(bytes[i - 1]))
                    && bytes.get(i + 1) == Some(&b'#') =>
                {
                    let hashes = bytes[i + 1..].iter().take_while(|&&c| c == b'#').count();
                    if bytes.get(i + 1 + hashes) == Some(&b'\'') {
                        quote = Some(ActiveQuote::Raw(hashes));
                        i += hashes + 2;
                    } else {
                        if step(i, b).is_break() {
                            return false;
                        }
                        i += 1;
                    }
                }
                _ => {
                    if step(i, b).is_break() {
                        return false;
                    }
                    i += 1;
                }
            },
        }
    }
    quote.is_some()
}

#[derive(Clone, Copy)]
struct Analyzer<'a> {
    ws: &'a StateWorkingSet<'a>,
    at: usize,
}

/// Whether `token` ends the pipeline element before it: a bar, or the end of a statement.
fn ends_an_element(token: TokenContents) -> bool {
    matches!(
        token,
        TokenContents::Pipe
            | TokenContents::ErrGreaterPipe
            | TokenContents::OutErrGreaterPipe
            | TokenContents::Semicolon
            | TokenContents::Eol
    )
}

/// The bracket a block is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opener {
    /// `(`, in which the end of a line goes on with the statement.
    Paren,
    /// `{`, in which `||` are the parameters of a closure.
    Brace,
}

impl Opener {
    /// The bracket `byte` is, where it is one that opens a block.
    fn of(byte: u8) -> Option<Self> {
        match byte {
            b'(' => Some(Self::Paren),
            b'{' => Some(Self::Brace),
            _ => None,
        }
    }
}

/// The words of a block that are written before the cursor, as the lexer reads them. What is
/// blank between two words is not among them: a comment, and the end of a line in parentheses,
/// where a statement goes on to the next.
struct Words<'a> {
    ws: &'a StateWorkingSet<'a>,
    words: Vec<Token>,
    /// Whether the last word is a quote or a group that is not closed.
    open: bool,
    /// The bracket the block is written in.
    opener: Option<Opener>,
}

impl<'a> Words<'a> {
    /// The words of the block that is written from `start` on, in the bracket `opener` or in
    /// none, before `at`.
    fn of(ws: &'a StateWorkingSet<'a>, start: usize, at: usize, opener: Option<Opener>) -> Self {
        let (mut words, error) = lex(
            ws.get_span_contents(Span::new(start, at)),
            start,
            &[],
            &[],
            true,
        );
        if opener == Some(Opener::Paren) {
            words.retain(|word| word.contents != TokenContents::Eol);
        }
        Self {
            ws,
            words,
            open: matches!(error, Some(ParseError::Unclosed(..))),
            opener,
        }
    }

    /// The word the cursor is against, which what is typed goes on with. A bar and the end of a
    /// statement end a word whatever follows them: `&&` alone is read as a bar, but `&&l` is a
    /// word, and so is `=l`.
    fn typed(&self, at: usize) -> Option<Span> {
        let last = self.words.last().filter(|word| word.span.end == at)?;
        let ends = self.ws.get_span_contents(last.span).last();
        (!matches!(ends, Some(b'|' | b';' | b'\n'))).then_some(last.span)
    }

    /// Which commands `word` can name where it is the first word of a statement, and `None`
    /// where it is not. A statement begins a block, a line, and an element of a pipeline, and the
    /// `NAME=value` words that set the environment of a command go before its name.
    ///
    /// A `^` is read with the word written against it, and a `%` with the word after it: after a
    /// `^` and a space is an argument of a program that has no name.
    fn command_at(&self, word: Span) -> Option<CommandScope> {
        let text = |token: &Token| self.ws.get_span_contents(token.span);
        let mut before = (self.words.iter().enumerate().rev())
            .skip_while(|(_, earlier)| earlier.span.end > word.start)
            .peekable();
        let percent = before.next_if(|(_, earlier)| text(earlier) == b"%");
        let sigil =
            percent.map_or_else(|| self.ws.get_span_contents(word).first(), |_| Some(&b'%'));
        let sets_env = |(_, earlier): &(usize, &Token)| {
            earlier.contents == TokenContents::Item && is_env_shorthand(text(earlier))
        };
        let begins = match before.find(|earlier| !sets_env(earlier)) {
            None => true,
            Some((index, earlier)) => match earlier.contents {
                contents if ends_an_element(contents) => true,
                // Bars are read in pairs from the first: `||` is a word, unless it is the
                // parameters of a closure.
                TokenContents::PipePipe => index == 0 && self.opener == Some(Opener::Brace),
                _ => false,
            },
        };
        begins.then(|| CommandScope::after(sigil.copied()))
    }
}

/// Whether the parser read all of `operand`, which an operator goes on with: what it gave up on
/// is gone on with by nothing that is known, and neither is an operation whose operator is no
/// operator or whose right side it gave up on. An operator it gave up on in an expression that
/// went wrong later is still known by its text.
fn is_read(ws: &StateWorkingSet, operand: &Expression) -> bool {
    match &operand.expr {
        Expr::Garbage => false,
        Expr::BinaryOp(_, op, rhs) => expr_operator(ws, op).is_some() && is_read(ws, rhs),
        _ => true,
    }
}

fn is_var_prefix(prefix: &str) -> bool {
    prefix.starts_with('$')
        && !prefix.starts_with("$\"")
        && !prefix.starts_with("$'")
        && !prefix.contains('.')
}

/// The pipeline `element` ends with when it assigns one: `let x = ls | get name`,
/// `$env.x = ls | get name`. Nothing is written around such a pipeline, so the text after the
/// element goes on with it.
fn assigned_pipeline<'a>(ws: &'a StateWorkingSet, element: &'a Expression) -> Option<&'a Block> {
    let mut last = unwrap_collect(element);
    loop {
        last = match &last.expr {
            Expr::Call(call) => call.arguments.last()?.expr()?,
            Expr::Keyword(keyword) => &keyword.expr,
            Expr::BinaryOp(_, _, assigned) => assigned,
            Expr::Block(id) | Expr::Subexpression(id) => {
                let block = ws.get_block(*id);
                let first = block.pipelines.first()?.elements.first()?;
                // What has a bracket around it begins after the bracket.
                let bare = first.expr.span.start == last.span.start;
                return (bare && last.span.end == element.span.end).then_some(block);
            }
            _ => return None,
        };
    }
}

fn is_scope_expr(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Block(_) | Expr::Closure(_) | Expr::Subexpression(_)
    )
}

fn expr_operator(ws: &StateWorkingSet, expr: &Expression) -> Option<Operator> {
    match expr.expr {
        Expr::Operator(op) => Some(op),
        Expr::Garbage => operator_from_bytes(ws.get_span_contents(expr.span)),
        _ => None,
    }
}

fn snap_to_char_boundary(ws: &StateWorkingSet, file_span: Span, at: usize) -> usize {
    let end = file_span.end.max(file_span.start);
    let clamped = at.max(file_span.start).min(end);
    let bytes = ws.get_span_contents(Span::new(file_span.start, end));
    let mut rel = (clamped - file_span.start).min(bytes.len());
    if let Ok(text) = std::str::from_utf8(bytes) {
        while rel > 0 && !text.is_char_boundary(rel) {
            rel -= 1;
        }
    } else {
        while rel > 0
            && bytes
                .get(rel)
                .is_some_and(|&b| (b & 0b1100_0000) == 0b1000_0000)
        {
            rel -= 1;
        }
    }
    file_span.start + rel
}

/// Analyze `block` at global byte offset `at` (inside `file_span`) in a single pass.
pub fn analyze<'a>(
    working_set: &'a StateWorkingSet,
    block: &'a Block,
    file_span: Span,
    at: usize,
) -> CursorSite<'a> {
    let az = Analyzer {
        ws: working_set,
        at: snap_to_char_boundary(working_set, file_span, at),
    };
    let written = Span::new(file_span.start.min(az.at), az.at);
    if ending(az.bytes(written), written.start).in_comment {
        return az.point(Wants::Comment);
    }
    let path = path_at(block, az.ws, az.at);
    if path.is_empty() {
        return az.what_is_assigned(az.analyze_gap(block, file_span.start, None));
    }
    let mut found = az.analyze_path(&path, file_span.start);
    let inner = std::mem::take(&mut found.frames);
    found.frames = frames(az.ws, block, &path);
    found.frames.extend(inner);
    found.condition = found.condition.or_else(|| condition_of(&path));
    az.what_is_assigned(found)
}

/// The block to complete in when `block`, a parse of text that stops at `at`, lost a group the
/// text leaves open there: the outermost such group parsed by itself, and in it the next one
/// that is lost again, and so on. `None` when `block` reads every group the cursor is in.
///
/// A parse of unfinished text loses groups: words the parser gave up on are read as nothing at
/// all (`for x in 0..<($rows | len`, `ls --exclude=(ls | get na`). The lexer still knows which
/// groups the cursor is in ([`ending`]), and a group reads the same whatever it is an argument
/// of, so each lost one is parsed as a value of its own. It is parsed where the first parse left off:
/// the scopes of the blocks the text leaves open are still entered in `working_set`, so the group
/// sees the variables around it, and what it declares goes into `working_set` too.
pub fn reread_open_groups(
    working_set: &mut StateWorkingSet,
    block: &Block,
    file_span: Span,
    at: usize,
) -> Option<Block> {
    let at = snap_to_char_boundary(working_set, file_span, at);
    let written = Span::new(file_span.start, at);
    let groups = ending(working_set.get_span_contents(written), written.start).groups;
    let mut read = readings_at(working_set, block, at);
    let mut reread: Option<Block> = None;
    let mut parses = 0;
    for open in groups {
        if reads_group(&read, open) {
            continue;
        }
        if parses == REREADS {
            break;
        }
        parses += 1;
        let group = parse_value(working_set, Span::new(open, at), &SyntaxShape::Any, None);
        // Data is read better where it is, as the argument it is: the keys of a record depend on
        // what the record is given to. The groups in it are still read, each as its own. A group
        // that has nothing in it yet is not known to be code.
        if is_data(&group) || matches!(group.expr, Expr::Garbage) {
            continue;
        }
        let group = Block {
            span: Some(group.span),
            pipelines: vec![Pipeline::from_vec(vec![group])],
            ..Block::new()
        };
        read = readings_at(working_set, &group, at);
        reread = Some(group);
    }
    reread
}

/// Whether `group` is a value that is written out: a record, a list or a table.
fn is_data(group: &Expression) -> bool {
    match &group.expr {
        Expr::FullCellPath(path) => is_data(&path.head),
        expr => matches!(expr, Expr::Record(_) | Expr::List(_) | Expr::Table(_)),
    }
}

/// How many groups [`reread_open_groups`] parses at most. Each is a parse of the rest of the text.
const REREADS: usize = 8;

/// What an expression around the cursor made of its text.
enum Reading {
    /// Code, whose group opens where the expression starts.
    Code,
    /// A text whose groups are each an expression of their own, or that was given up on.
    Parts,
    /// Something whose groups are not code: a signature, a bare word.
    Whole,
}

/// Where each expression of `block` that reaches `at` starts, outermost first, and its reading.
fn readings_at(working_set: &StateWorkingSet, block: &Block, at: usize) -> Vec<(usize, Reading)> {
    let reading = |expr: &Expression| match &expr.expr {
        Expr::Block(_)
        | Expr::Closure(_)
        | Expr::Subexpression(_)
        | Expr::MatchBlock(_)
        | Expr::RowCondition(_) => Reading::Code,
        Expr::Garbage
        | Expr::Call(_)
        | Expr::ExternalCall(..)
        | Expr::Keyword(_)
        | Expr::BinaryOp(..)
        | Expr::UnaryNot(_)
        | Expr::Collect(..)
        | Expr::AttributeBlock(_) => Reading::Parts,
        _ => Reading::Whole,
    };
    (path_at(block, working_set, at).iter())
        .map(|(_, expr)| (expr.span.start, reading(expr)))
        .collect()
}

/// Whether the group opened at `open` was read for what it is, by the innermost of the
/// expressions in `read` that starts no later.
fn reads_group(read: &[(usize, Reading)], open: usize) -> bool {
    let around = read.partition_point(|(start, _)| *start <= open);
    match read[..around].last() {
        Some((start, Reading::Code)) => *start == open,
        Some((_, Reading::Whole)) => true,
        Some((_, Reading::Parts)) | None => false,
    }
}

impl<'a> Analyzer<'a> {
    fn bytes(self, span: Span) -> &'a [u8] {
        self.ws
            .get_span_contents(Span::new(span.start, span.end.max(span.start)))
    }

    fn slice(self, span: Span) -> String {
        let end = self.at.max(span.start).min(span.end.max(span.start));
        String::from_utf8_lossy(self.bytes(Span::new(span.start, end))).into_owned()
    }

    fn site(self, replace: Span, prefix: String, wants: Wants<'a>) -> CursorSite<'a> {
        CursorSite {
            at: self.at,
            replace,
            prefix,
            wants,
            frames: Vec::new(),
            condition: None,
        }
    }

    fn here(self, replace: Span, wants: Wants<'a>) -> CursorSite<'a> {
        self.site(replace, self.slice(replace), wants)
    }

    fn point(self, wants: Wants<'a>) -> CursorSite<'a> {
        self.site(Span::point(self.at), String::new(), wants)
    }

    fn var_or_literal(self, replace: Span) -> CursorSite<'a> {
        let prefix = self.slice(replace);
        let wants = if is_var_prefix(&prefix) {
            Wants::Variable
        } else {
            Wants::Literal
        };
        self.site(replace, prefix, wants)
    }

    /// `found` as an assignment takes it: `$env.x = foo` runs a command, and a program only where
    /// a `^` says it is one, as the word is as likely a string that lacks its quotes.
    fn what_is_assigned(self, mut found: CursorSite<'a>) -> CursorSite<'a> {
        let assigned_here = |frame: &Frame<'a>| match &unwrap_collect(frame.element).expr {
            Expr::BinaryOp(_, op, _) => {
                matches!(expr_operator(self.ws, op), Some(Operator::Assignment(_)))
                    && op.span.end <= found.replace.start
                    && self.blank(op.span.end, found.replace.start)
            }
            _ => false,
        };
        if let Wants::Command { scope } = &mut found.wants
            && *scope == CommandScope::All
            && found.frames.iter().any(assigned_here)
        {
            *scope = CommandScope::InternalsOnly;
        }
        found
    }

    fn blank(self, from: usize, to: usize) -> bool {
        self.bytes(Span::new(from.min(to), to))
            .iter()
            .all(u8::is_ascii_whitespace)
    }

    fn command(self, head: Span, element: Span) -> CursorSite<'a> {
        let is_sigil = |b: &u8| matches!(b, b'^' | b'%');
        let sigil = self
            .bytes(head)
            .first()
            .copied()
            .filter(is_sigil)
            .or_else(|| {
                let prev = head.start.checked_sub(1)?;
                self.bytes(Span::new(prev, head.start))
                    .first()
                    .copied()
                    .filter(is_sigil)
            });
        if self.at < head.start {
            return self.point(Wants::Literal);
        }
        let replace = if element.end > self.at {
            head
        } else {
            Span::new(head.start, head.end.max(element.end))
        };
        let scope = CommandScope::after(sigil);
        self.here(replace, Wants::Command { scope })
    }

    fn command_group_site(self, span: Span, trim_to_first: bool) -> Option<CursorSite<'a>> {
        let word_end = command_group_active(self.ws, span, self.at)?;
        let replace = if trim_to_first && span.end > self.at && self.at <= word_end {
            Span::new(span.start, word_end)
        } else {
            Span::new(span.start, span.end.max(self.at))
        };
        let scope = if self.at <= word_end {
            CommandScope::All
        } else {
            CommandScope::InternalsOnly
        };
        Some(self.here(replace, Wants::Command { scope }))
    }

    fn analyze_path(self, path: &[(Role, &'a Expression)], file_start: usize) -> CursorSite<'a> {
        let Some(&(leaf_role, leaf)) = path.last() else {
            return self.point(Wants::Path);
        };
        if let Some(found) = self.attribute_site(path) {
            return found;
        }
        if leaf_role == Role::Redirection {
            let typed = self.slice(leaf.span);
            if is_var_prefix(&typed) {
                return self.site(leaf.span, typed, Wants::Variable);
            }
            if let Some(found) = self.check_cell_path(path) {
                return found;
            }
            return self.here(leaf.span, Wants::Redirection);
        }
        if let Some(found) = self
            .spec_site(path)
            .or_else(|| (path.iter().rev()).find_map(|(_, expr)| self.declared_type(expr)))
        {
            return found;
        }
        let typed = self.slice(leaf.span);
        if is_var_prefix(&typed) {
            return self.site(leaf.span, typed, Wants::Variable);
        }
        if let Some(found) = self
            .check_cell_path(path)
            .or_else(|| self.check_record(path))
            .or_else(|| self.check_condition(path))
            .or_else(|| self.check_match(path))
            .or_else(|| {
                path.iter().rev().find_map(|(_, e)| match e.expr {
                    Expr::Closure(_) | Expr::Block(_) => self.closure_param_site(e.span),
                    _ => None,
                })
            })
        {
            return found;
        }
        for (index, (_, expr)) in path.iter().enumerate().rev() {
            let nested = path[index + 1..].iter().any(|(_, c)| {
                is_scope_expr(&c.expr)
                    || matches!(
                        c.expr,
                        Expr::RowCondition(_) | Expr::List(_) | Expr::Record(_) | Expr::Table(_)
                    )
            });
            match &expr.expr {
                Expr::ExternalCall(head, args) if !nested => {
                    return self.analyze_external(expr, head, args);
                }
                Expr::Call(call) if !nested => return self.analyze_call(call, expr.span),
                _ => {}
            }
        }
        if let Expr::Block(id) | Expr::Closure(id) | Expr::Subexpression(id) = leaf.expr {
            let text = self.bytes(leaf.span);
            let first = text.first().copied();
            let closed = text.len() > 1
                && ((first == Some(b'{') && text.last() == Some(&b'}'))
                    || (first == Some(b'(') && text.last() == Some(&b')')));
            let inner = self.ws.get_block(id);
            let in_open = !closed
                && self.at == leaf.span.end
                && (text == b"("
                    || !inner.pipelines.is_empty()
                    || text.last().is_some_and(u8::is_ascii_whitespace));
            if leaf.span.start < self.at && (self.at < leaf.span.end || in_open) {
                let start = leaf.span.start + usize::from(matches!(first, Some(b'{' | b'(')));
                return self.analyze_gap(inner, start, first.and_then(Opener::of));
            }
        }
        if let Some(block_id) = path.iter().rev().find_map(|(_, e)| match e.expr {
            Expr::RowCondition(id) => Some(id),
            _ => None,
        }) {
            if let Expr::RowCondition(_) = leaf.expr
                && let Some(wants) = last_before(self.ws, self.ws.get_block(block_id), self.at)
                    .and_then(|(_, last)| after_operand(self.ws, last, true))
            {
                return self.point(wants);
            }
            let span = if matches!(leaf.expr, Expr::RowCondition(_)) {
                Span::point(self.at)
            } else {
                leaf.span
            };
            return self.here(span, Wants::RowCondition { block_id });
        }
        if matches!(leaf_role, Role::Pipeline { .. })
            && matches!(
                leaf.expr,
                Expr::String(_) | Expr::GlobPattern(..) | Expr::Garbage | Expr::Nothing
            )
        {
            if let Expr::Garbage = leaf.expr {
                let around = (path.iter().rev().skip(1))
                    .find_map(|(_, e)| is_scope_expr(&e.expr).then_some(e.span.start));
                let opener = around
                    .and_then(|open| self.bytes(Span::new(open, open + 1)).first().copied())
                    .and_then(Opener::of);
                // What is assigned is a block that nothing is written around.
                let start = around.map_or(file_start, |open| open + usize::from(opener.is_some()));
                let words = Words::of(self.ws, start, self.at, opener);
                if words.open {
                    return self.point(Wants::Literal);
                }
                if words.command_at(leaf.span).is_none() {
                    return self.here(leaf.span, Wants::Literal);
                }
                if let Some(found) = self.command_group_site(leaf.span, true) {
                    return found;
                }
                if keyword_word_end(self.ws, leaf.span).is_some_and(|end| self.at > end) {
                    let end = self.at.min(leaf.span.end);
                    let written = self.bytes(Span::new(leaf.span.start, end));
                    let word_start = match written.iter().rposition(u8::is_ascii_whitespace) {
                        Some(gap) if self.at <= leaf.span.end => leaf.span.start + gap + 1,
                        _ => self.at,
                    };
                    return self.var_or_literal(Span::new(word_start, self.at));
                }
                // What the parser gave up on is read by its words: the word at the cursor names
                // a command where it begins a statement, and is elsewhere a path.
                let rest = self.bytes(Span::new(self.at, leaf.span.end));
                let more = rest
                    .iter()
                    .take_while(|byte| !byte.is_ascii_whitespace())
                    .count();
                let typed = words.typed(self.at).map_or(self.at, |word| word.start);
                let word = Span::new(typed, self.at + more);
                return match words.command_at(word) {
                    Some(scope) => self.here(word, Wants::Command { scope }),
                    None => self.here(word, Wants::Path),
                };
            }
            // A word in quotes is a value, and one in backticks still names a command.
            if Quoted::whole(self.bytes(leaf.span)).is_some_and(|quoted| quoted.quote != b'`') {
                return self.here(leaf.span, Wants::Literal);
            }
            return self.command(leaf.span, leaf.span);
        }
        match &leaf.expr {
            Expr::List(_) | Expr::Table(_) => {
                let raw = self.bytes(leaf.span);
                let closed = raw.len() >= 2 && raw.ends_with(b"]");
                if self.at < leaf.span.end || !closed {
                    return self.point(Wants::Literal);
                }
            }
            Expr::StringInterpolation(_) | Expr::GlobInterpolation(..) => {
                let raw = self.bytes(leaf.span);
                let has_unclosed_err = self.ws.parse_errors.iter().any(|err| {
                    matches!(
                        err,
                        ParseError::Unclosed(_, sp, _, _)
                            if sp.start >= leaf.span.start && sp.end <= leaf.span.end
                    )
                });
                let closed = !has_unclosed_err
                    && raw
                        .strip_prefix(b"$")
                        .is_some_and(|raw| !is_unclosed_bytes(raw));
                if self.at < leaf.span.end || !closed {
                    return self.point(Wants::Literal);
                }
            }
            _ => {}
        }
        let in_container = path
            .iter()
            .rev()
            .skip(1)
            .take_while(|(_, e)| !is_scope_expr(&e.expr))
            .any(|(_, e)| {
                matches!(
                    e.expr,
                    Expr::StringInterpolation(_)
                        | Expr::GlobInterpolation(..)
                        | Expr::List(_)
                        | Expr::Table(_)
                )
            });
        if in_container {
            return self.here(leaf.span, Wants::Literal);
        }
        let wants = match leaf.expr {
            Expr::String(_)
            | Expr::RawString(_)
            | Expr::GlobPattern(..)
            | Expr::Filepath(..)
            | Expr::Directory(..)
            | Expr::Garbage => Wants::Path,
            _ if is_operator_lhs(&leaf.expr) => Wants::Literal,
            _ => Wants::Path,
        };
        self.here(leaf.span, wants)
    }

    /// The site in the attributes of a definition, when the cursor is on the name of one, on the
    /// first word of the definition, or between them.
    ///
    /// An attribute is a call that ends with its line. What follows its name on that line is an
    /// argument of it (`@example "one" { 1 } --res`), read like any other call's, and it takes a
    /// new line to begin another attribute or the definition they are for.
    fn attribute_site(self, path: &[(Role, &'a Expression)]) -> Option<CursorSite<'a>> {
        let &(role, leaf) = path.last()?;
        match (role, &leaf.expr) {
            (Role::Attribute(_), Expr::Call(call)) => {
                (self.at <= call.head.end).then(|| self.here(call.head, Wants::Attribute))
            }
            (Role::Attribute(_), _) => Some(self.attribute_name(leaf)),
            (Role::AttributeItem, Expr::Call(call)) if self.at > call.head.end => None,
            (Role::AttributeItem, item) => {
                let attributes =
                    path.iter()
                        .rev()
                        .nth(1)
                        .and_then(|(_, around)| match &around.expr {
                            Expr::AttributeBlock(attributes) => Some(&attributes.attributes),
                            _ => None,
                        })?;
                // The parser puts an empty definition at the end of a name that names nothing
                // yet. The name is what is being typed.
                let naming = attributes.last().map(|last| &last.expr).filter(|name| {
                    matches!(name.expr, Expr::Garbage) && name.span.touches(self.at)
                });
                Some(match (naming, item) {
                    (Some(name), _) => self.attribute_name(name),
                    (None, Expr::Call(call)) => self.here(call.head, Wants::AttributableItem),
                    (None, _) => self.defining_words(leaf),
                })
            }
            (_, Expr::AttributeBlock(attributes)) => {
                Some(self.after_attributes(attributes, opener_around(self.ws, path)))
            }
            _ => None,
        }
    }

    /// The site on `name`, which is after an `@` and names no attribute yet. A name is written
    /// against its `@` and is one word until it names something: `@ example` is not an attribute.
    fn attribute_name(self, name: &Expression) -> CursorSite<'a> {
        let written = self.bytes(Span::new(name.span.start.min(self.at), self.at));
        if written.iter().any(u8::is_ascii_whitespace) {
            self.point(Wants::Literal)
        } else {
            self.here(name.span, Wants::Attribute)
        }
    }

    /// The words that say what `item`, which attributes are for, defines: `export def`. They are
    /// what is completed until more than them is written, and then nothing is, since the parser
    /// did not read a definition.
    fn defining_words(self, item: &Expression) -> CursorSite<'a> {
        // An item that is not written is where the attributes end, not at the cursor.
        let start = if item.span.start == item.span.end {
            self.at
        } else {
            item.span.start.min(self.at)
        };
        let written = Span::new(start, self.at);
        let mut finished: Vec<_> = (self.bytes(written))
            .split(u8::is_ascii_whitespace)
            .collect();
        // The last is the word the cursor is in, which is empty after a space.
        finished.pop();
        finished.retain(|word| !word.is_empty());
        match finished.as_slice() {
            [] | [b"export"] => self.here(written, Wants::AttributableItem),
            _ => self.point(Wants::Literal),
        }
    }

    /// What goes after the attributes of `block`, written in the bracket `opener` or in none, that
    /// end before the cursor: an argument of the last of them while its line goes on, and after
    /// all of them the definition they are for. In parentheses a line goes on to the next.
    fn after_attributes(self, block: &'a AttributeBlock, opener: Option<Opener>) -> CursorSite<'a> {
        let ended = |attribute: &Attribute| attribute.expr.span.end <= self.at;
        let Some(index) = block.attributes.iter().rposition(ended) else {
            return self.point(Wants::Literal);
        };
        let last = &block.attributes[index].expr;
        let line_goes_on = !self
            .bytes(Span::new(last.span.end, self.at))
            .iter()
            .any(|&byte| byte == b';' || (byte == b'\n' && opener != Some(Opener::Paren)));
        match &last.expr {
            Expr::Call(call) if line_goes_on => self.analyze_call(call, last.span),
            _ if line_goes_on || index + 1 < block.attributes.len() => self.point(Wants::Literal),
            _ => self.defining_words(&block.item),
        }
    }

    /// What goes at the cursor when it is in none of the expressions of `block`, which is written
    /// from `start` on, in the bracket `opener` or in none.
    fn analyze_gap(self, block: &'a Block, start: usize, opener: Option<Opener>) -> CursorSite<'a> {
        let start = start.min(self.at);
        // The name of an attribute is written against its `@`.
        if self.bytes(Span::new(start, self.at)).ends_with(b"@") {
            return self.point(Wants::Attribute);
        }
        // A redirection that has no target yet, `ls o> ⌶`, takes one here.
        if let Some(operator) = untargeted_redirection(block)
            && operator.end < self.at
            && self.blank(operator.end, self.at)
        {
            return self.point(Wants::Redirection);
        }
        let words = Words::of(self.ws, start, self.at, opener);
        let last = last_element(block, self.at);
        if let Some(found) = last.and_then(|(_, declaration)| self.declared_type(declaration)) {
            return found;
        }
        let after = |(_, element): &(Role, &Expression)| {
            let end = element.span.end;
            words
                .words
                .iter()
                .filter(move |word| word.span.start >= end)
        };
        // Attributes are not done at the end of their line: the definition they are for follows
        // on the next, until it is written.
        let attributes = last.filter(|prev| match &unwrap_collect(prev.1).expr {
            Expr::AttributeBlock(attributes) => {
                let ends = |word: &Token| {
                    matches!(word.contents, TokenContents::Eol | TokenContents::Semicolon)
                };
                !matches!(attributes.item.expr, Expr::Call(_))
                    && after(prev).all(ends)
                    && after(prev).count() <= 1
            }
            _ => false,
        });
        // The element the cursor goes on with is the last one, where no word is written after
        // it and the cursor begins no statement.
        let word = words.typed(self.at).unwrap_or(Span::point(self.at));
        let named = words.command_at(word);
        let goes_on = |last: &(Role, &Expression)| after(last).next().is_none();
        let prev = attributes.or_else(|| named.is_none().then(|| last.filter(goes_on))?);
        let Some((mut role, mut element)) = prev else {
            let scope = named.unwrap_or(CommandScope::All);
            return self.here(word, Wants::Command { scope });
        };
        if role == Role::Redirection
            && !is_unclosed_string(self.ws, element)
            && let Some(owner) = redirection_owner(block, element)
        {
            (role, element) = owner;
        }
        let mut found = if let Some(assigned) = assigned_pipeline(self.ws, element) {
            let written_from = assigned.span.map_or(self.at, |span| span.start);
            let in_parentheses = opener.filter(|&open| open == Opener::Paren);
            self.analyze_gap(assigned, written_from, in_parentheses)
        } else {
            match &unwrap_collect(element).expr {
                Expr::Call(call) => self.analyze_call(call, element.span),
                Expr::ExternalCall(head, args) => self.analyze_external(element, head, args),
                Expr::AttributeBlock(attributes) => self.after_attributes(attributes, opener),
                _ if is_unclosed_string(self.ws, element) => self.point(Wants::Literal),
                Expr::Garbage => {
                    self.command_group_site(element.span, false)
                        .unwrap_or_else(|| {
                            if keyword_word_end(self.ws, element.span)
                                .is_some_and(|end| self.at > end)
                            {
                                self.point(Wants::Literal)
                            } else {
                                self.point(
                                    after_operand(self.ws, element, false).unwrap_or(Wants::Path),
                                )
                            }
                        })
                }
                _ => self.point(after_operand(self.ws, element, false).unwrap_or(Wants::Path)),
            }
        };
        if let Role::Pipeline {
            pipeline,
            element: index,
        } = role
        {
            let frame = Frame {
                block,
                element,
                pipeline,
                index,
            };
            found.frames.insert(0, frame);
        }
        found
    }
    fn analyze_external(
        self,
        call: &'a Expression,
        head: &'a Expression,
        args: &'a [ExternalArgument],
    ) -> CursorSite<'a> {
        if self.at <= head.span.end {
            return self.command(head.span, call.span);
        }
        // The word after a `%` and a space is the command the `%` runs. Where it names none
        // yet, the parser reads it as the first argument of a program that has no name.
        if head.span.is_empty()
            && self.bytes(call.span).starts_with(b"%")
            && let Some(named) = args.first().map(|first| first.expr().span)
            && named.touches(self.at)
        {
            let scope = CommandScope::BuiltinsOnly;
            return self.here(named, Wants::Command { scope });
        }
        if args.is_empty() && matches!(self.bytes(head.span), b"not" | b"!") {
            return self.point(Wants::Literal);
        }
        if args.is_empty()
            && self.blank(head.span.end, self.at)
            && is_file_redirection(self.bytes(head.span), false)
        {
            return self.point(Wants::Redirection);
        }
        if let Some(span) = args
            .iter()
            .map(|a| a.expr().span)
            .find(|s| s.touches(self.at))
        {
            return self.here(span, Wants::External { head, args });
        }
        if let Some(last) = args.iter().rfind(|a| a.expr().span.end < self.at)
            && self.blank(last.expr().span.end, self.at)
            && is_file_redirection(self.bytes(last.expr().span), true)
        {
            return self.point(Wants::Redirection);
        }
        self.point(Wants::External { head, args })
    }
    fn analyze_call(self, call: &'a Call, element: Span) -> CursorSite<'a> {
        if self.at <= call.head.end {
            return self.command(call.head, element);
        }
        let sig = self.ws.get_decl_signature_shared(call.decl_id);
        if let Some(Argument::Positional(last)) = call.arguments.last()
            && let Expr::Keyword(kw) = &last.expr
            && let Expr::Call(inner_call) = &kw.expr.expr
            && self.at >= inner_call.head.start
        {
            return self.analyze_call(inner_call, kw.expr.span);
        }
        if is_command_group_call(self.ws, call, &sig) && call.end_of_options.is_none() {
            let sub_slot = match call.arguments.as_slice() {
                [] => true,
                [Argument::Positional(e) | Argument::Unknown(e)] => {
                    self.at <= e.span.end && !self.bytes(e.span).starts_with(b"-")
                }
                _ => false,
            };
            if sub_slot {
                let replace = Span::new(call.head.start, element.end.max(self.at));
                let scope = CommandScope::InternalsOnly;
                return self.here(replace, Wants::Command { scope });
            }
        }
        if let Some(found) = self.check_braceless_block_call(call, &sig) {
            return found;
        }
        let touched = call
            .arguments
            .iter()
            .position(|a| a.span().touches(self.at));
        let argument = touched.unwrap_or_else(|| {
            let before = call
                .arguments
                .iter()
                .take_while(|a| a.span().end <= self.at);
            before.count()
        });
        let in_call = |slot, argument| Wants::Call {
            call,
            slot,
            argument,
        };
        if let Some(eoo) = call.end_of_options
            && eoo.touches(self.at)
        {
            return self.here(eoo, in_call(Slot::FlagName, argument));
        }
        let after_eoo = call.end_of_options.is_some_and(|eoo| self.at > eoo.end);
        for (i, arg) in call.arguments.iter().enumerate() {
            let sp = arg.span();
            if !sp.touches(self.at) {
                continue;
            }
            match arg {
                Argument::Named((long, short, val_expr)) => {
                    let flag = FlagRef::from_named(long, short.as_ref());
                    let nspan = short
                        .as_ref()
                        .filter(|_| long.item.is_empty())
                        .unwrap_or(long)
                        .span;
                    let value = in_call(Slot::FlagValue(flag), i);
                    if let Some(val) = val_expr
                        && val.span.touches(self.at)
                    {
                        return self.here(val.span, value);
                    }
                    let raw_end = self.at.max(sp.start).min(sp.end.max(sp.start));
                    let raw_bytes = self.bytes(Span::new(sp.start, raw_end));
                    if let Some(eq) = raw_bytes.iter().position(|&b| b == b'=') {
                        return self.here(Span::new(sp.start + eq + 1, sp.end.max(self.at)), value);
                    }
                    if !after_eoo {
                        // The name is the word the flag is written in, a batch's whole `-al`.
                        let name = match nspan.touches(self.at) {
                            true => call.flag_word(i).unwrap_or(nspan),
                            false => sp,
                        };
                        return self.here(name, in_call(Slot::FlagName, i));
                    }
                }
                Argument::Positional(expr)
                    if matches!(expr.expr, Expr::Garbage)
                        && self.bytes(expr.span) == b"\\"
                        && let Some(prev) =
                            i.checked_sub(1).and_then(|p| call.arguments.get(p))
                        && matches!(prev, Argument::Positional(_))
                        && prev.span().end == expr.span.start
                        && self.ws.parse_errors.iter().any(|err| {
                            matches!(err, ParseError::Unclosed(d, opener, _, _)
                                if d == "\"" && opener.start == prev.span().start)
                        }) =>
                {
                    let span = Span::new(prev.span().start, expr.span.end);
                    let slot = Slot::Positional(call.positionals_before(i - 1));
                    return self.here(span, in_call(slot, i - 1));
                }
                // What is spread is a list, and its words are paths as much as anything.
                Argument::Spread(expr) => return self.here(expr.span, Wants::Path),
                Argument::Positional(expr) | Argument::Unknown(expr) => {
                    let slot = match self.slice(expr.span).starts_with('-') && !after_eoo {
                        true => Slot::FlagName,
                        false => Slot::Positional(call.positionals_before(i)),
                    };
                    return self.here(expr.span, in_call(slot, i));
                }
            }
        }
        if let Some(flag) = pending_flag_value(call, self.ws, self.at) {
            return self.point(in_call(Slot::FlagValue(flag), argument));
        }
        let positionals = || {
            call.arguments
                .iter()
                .take_while(|arg| arg.span().end <= self.at)
                .filter(|arg| matches!(arg, Argument::Positional(_) | Argument::Unknown(_)))
                .count()
        };
        let last_pos = call.arguments.iter().rfind(|a| a.span().end <= self.at);
        if let Some(Argument::Positional(last)) = last_pos
            && self.blank(last.span.end, self.at)
        {
            let pos_idx = positionals().saturating_sub(1);
            let pos_shape = sig.get_positional(pos_idx).map(|p| &p.shape);
            let is_row = pos_shape == Some(&SyntaxShape::RowCondition);
            let is_math = pos_shape == Some(&SyntaxShape::MathExpression);
            let unwrapped = unwrap_collect(last);
            let block_cond = |id: BlockId, fallback: Wants<'a>| {
                last_before(self.ws, self.ws.get_block(id), self.at)
                    .and_then(|(_, term)| after_operand(self.ws, term, true))
                    .unwrap_or(fallback)
            };
            let found = match unwrapped.expr {
                Expr::RowCondition(id) => {
                    Some((block_cond(id, Wants::RowCondition { block_id: id }), true))
                }
                Expr::Subexpression(id) if is_row => Some((block_cond(id, Wants::Literal), true)),
                Expr::BinaryOp(..) | Expr::UnaryNot(_) | Expr::Keyword(_) => {
                    after_operand(self.ws, unwrapped, is_row).map(|w| (w, is_row))
                }
                Expr::FullCellPath(_) if is_row => {
                    after_operand(self.ws, unwrapped, true).map(|w| (w, true))
                }
                _ if is_math => after_operand(self.ws, unwrapped, false).map(|w| (w, false)),
                _ => None,
            };
            if let Some((wants, in_condition)) = found {
                let mut res = self.point(wants);
                res.condition = in_condition.then_some((call, pos_idx));
                return res;
            }
        }
        if let Some(last_arg) = call.arguments.iter().rfind(|a| a.span().end < self.at)
            && self.blank(last_arg.span().end, self.at)
        {
            let allow_bare = !matches!(last_arg.expr().map(|e| &e.expr), Some(Expr::Garbage));
            if is_file_redirection(self.bytes(last_arg.span()), allow_bare) {
                return self.point(Wants::Redirection);
            }
        }
        // A block that is not written as one is not done with, and what follows it is no
        // parameter of its own: in `if $x => ⌶` the `=>` is no block, and `else` does not follow.
        let last_positional = call.positional_iter().enumerate().last();
        let unwritten_block = last_positional.is_some_and(|(index, arg)| {
            sig.get_positional(index).map(|p| &p.shape) == Some(&SyntaxShape::Block)
                && matches!(arg.expr, Expr::Garbage)
                && !self.bytes(arg.span).starts_with(b"{")
        });
        if unwritten_block {
            return self.point(Wants::Literal);
        }
        self.point(in_call(Slot::Positional(positionals()), argument))
    }
    fn check_cell_path(self, path: &[(Role, &'a Expression)]) -> Option<CursorSite<'a>> {
        path.iter().rev().find_map(|(_, expr)| {
            let Expr::FullCellPath(fcp) = &expr.expr else {
                return None;
            };
            let bare = fcp.tail.first().is_some_and(|m| m.span() == fcp.head.span);
            if self.at <= fcp.head.span.end && !bare {
                return None;
            }
            let (mut members, mut replace, mut on_member) =
                (Vec::new(), Span::point(self.at), false);
            for member in &fcp.tail {
                let span = member.span();
                if span.touches(self.at) {
                    replace = span;
                    on_member = true;
                    break;
                }
                if span.end < self.at {
                    members.push(member.clone());
                }
            }
            if !bare && !on_member {
                let prev_end = members.last().map_or(fcp.head.span.end, |m| m.span().end);
                if !self
                    .bytes(Span::new(prev_end.min(self.at), self.at))
                    .contains(&b'.')
                {
                    return None;
                }
            }
            Some(self.here(
                replace,
                Wants::CellPath {
                    head: &fcp.head,
                    members,
                    path: expr,
                },
            ))
        })
    }
    fn check_record(self, path: &[(Role, &'a Expression)]) -> Option<CursorSite<'a>> {
        let (idx, items, record) =
            path.iter()
                .enumerate()
                .rev()
                .find_map(|(idx, (_, e))| match &e.expr {
                    Expr::Record(items) => Some((idx, items, e)),
                    _ => None,
                })?;
        let has_colon = |k: &Expression| {
            !matches!(k.expr, Expr::Garbage) || self.bytes(k.span).trim_ascii_end().ends_with(b":")
        };
        let key_of = |pair: Option<&RecordItem>| match pair {
            Some(RecordItem::Pair(k, _)) => record_key_name(self.ws, k),
            _ => None,
        };
        let existing_except = |skip: Option<usize>| -> Vec<String> {
            items
                .iter()
                .enumerate()
                .filter(|(i, _)| Some(*i) != skip)
                .filter_map(|(_, it)| match it {
                    RecordItem::Pair(k, _) if has_colon(k) => record_key_name(self.ws, k),
                    _ => None,
                })
                .collect()
        };
        // A key can be the value of a variable, and is completed as the variable then.
        let key_at = |span: Span, pair: usize| {
            let typed = self.slice(span);
            if is_var_prefix(&typed) {
                return self.site(span, typed, Wants::Variable);
            }
            let existing = existing_except(Some(pair));
            self.site(span, typed, Wants::RecordKey { existing })
        };
        match path.get(idx + 1) {
            Some((Role::RecordKey(pair), child)) => {
                let mut span = child.span;
                if matches!(child.expr, Expr::Garbage)
                    && self.bytes(span).ends_with(b":")
                    && self.at < span.end
                {
                    span = Span::new(span.start, span.end - 1);
                }
                Some(key_at(span, *pair))
            }
            Some((Role::RecordVal(pair), child))
                if idx + 2 == path.len()
                    && !is_scope_expr(&child.expr)
                    && !matches!(child.expr, Expr::Call(_) | Expr::ExternalCall(..)) =>
            {
                if let Some(RecordItem::Pair(k, v)) = items.get(*pair)
                    && !has_colon(k)
                    && v.span.start == v.span.end
                    && k.span.touches(self.at)
                {
                    return Some(key_at(k.span, *pair));
                }
                let key = key_of(items.get(*pair))?;
                Some(self.here(child.span, Wants::RecordValue { key }))
            }
            Some(_) => None,
            None => {
                let before = self.bytes(Span::new(record.span.start.min(self.at), self.at));
                let prev_pair = items.iter().rfind(|it| match it {
                    RecordItem::Pair(k, _) => k.span.end <= self.at,
                    RecordItem::Spread(_, s) => s.span.end <= self.at,
                });
                match key_of(prev_pair) {
                    Some(key) if before.trim_ascii_end().ends_with(b":") => {
                        Some(self.point(Wants::RecordValue { key }))
                    }
                    _ => Some(self.point(Wants::RecordKey {
                        existing: existing_except(None),
                    })),
                }
            }
        }
    }
    fn check_condition(self, path: &[(Role, &'a Expression)]) -> Option<CursorSite<'a>> {
        path.iter().enumerate().rev().find_map(|(index, (_, expr))| {
            let Expr::BinaryOp(lhs, op_expr, rhs) = &expr.expr else { return None };
            if path[index + 1..].iter().any(|(_, inner)| is_scope_expr(&inner.expr)) {
                return None;
            }
            if op_expr.span.touches(self.at) {
                return is_read(self.ws, lhs)
                    .then(|| self.here(op_expr.span, Wants::Operator { lhs }));
            }
            // An item of the list that `in` looks through is compared as one value is.
            let list = match &rhs.expr {
                Expr::FullCellPath(path) if path.tail.is_empty() => &path.head.expr,
                written => written,
            };
            if let (Expr::List(items), Some(op @ Operator::Comparison(Comparison::In | Comparison::NotIn))) =
                (list, expr_operator(self.ws, op_expr))
                && rhs.span.start < self.at
                && (self.at < rhs.span.end || self.bytes(rhs.span).last() != Some(&b']'))
            {
                let wants = Wants::Operand { lhs, op };
                let typed = items.iter().find(|item| item.expr().span.touches(self.at));
                return Some(match typed {
                    Some(item) => self.here(item.expr().span, wants),
                    None => self.point(wants),
                });
            }
            let non_atom_rhs = is_scope_expr(&rhs.expr) || matches!(
                    rhs.expr,
                    Expr::Call(_) | Expr::ExternalCall(..) | Expr::Record(_) | Expr::List(_)
                        | Expr::Table(_) | Expr::Var(_)
                ) || matches!(
                    &rhs.expr,
                    Expr::FullCellPath(p) if !p.tail.is_empty() || matches!(p.head.expr, Expr::Var(_))
                );
            if !rhs.span.touches(self.at) || non_atom_rhs {
                return None;
            }
            let wants = match expr_operator(self.ws, op_expr) {
                Some(Operator::Boolean(_) | Operator::Assignment(_)) | None => Wants::Literal,
                Some(op) => Wants::Operand { lhs, op },
            };
            Some(self.here(rhs.span, wants))
        })
    }
    fn closure_param_site(self, closure_span: Span) -> Option<CursorSite<'a>> {
        let bytes = self.bytes(closure_span);
        if bytes.first() != Some(&b'{') {
            return None;
        }
        let open_rel = 1 + bytes[1..].iter().position(|b| !b.is_ascii_whitespace())?;
        let open_pipe = closure_span.start + open_rel;
        if bytes.get(open_rel) != Some(&b'|') || self.at <= open_pipe {
            return None;
        }
        let (mut depth, mut close_rel) = (0usize, None);
        walk_unquoted(&bytes[open_rel + 1..], |rel, b| {
            match b {
                b'<' | b'[' | b'(' | b'{' => depth += 1,
                b'>' | b']' | b')' | b'}' => depth = depth.saturating_sub(1),
                b'|' if depth == 0 => {
                    close_rel = Some(open_rel + 1 + rel);
                    return ControlFlow::Break(());
                }
                _ => {}
            }
            ControlFlow::Continue(())
        });
        if self.at > close_rel.map_or(closure_span.end, |rel| closure_span.start + rel) {
            return None;
        }
        let before = self.bytes(Span::new(open_pipe + 1, self.at));
        let is_w =
            |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'$') || !b.is_ascii();
        let typed_len = before.iter().rev().take_while(|b| is_w(b)).count();
        let (mut angle, mut saw_colon) = (0usize, false);
        for &b in &before[..before.len() - typed_len] {
            match b {
                b'<' => angle += 1,
                b'>' => angle = angle.saturating_sub(1),
                b',' if angle == 0 => saw_colon = false,
                b':' if angle == 0 => saw_colon = true,
                _ => {}
            }
        }
        let wants = if saw_colon {
            Wants::Spec(SpecPart::TypeName { of_word: false })
        } else {
            Wants::Literal
        };
        Some(self.here(Span::new(self.at - typed_len, self.at), wants))
    }
    /// The site on the word where the block of `call` is to be: of an `if` or a `while` after
    /// its condition, of a `for` after what it loops over. The parser reads that word as the
    /// block; it is what the expression before it goes on with.
    fn check_braceless_block_call(self, call: &'a Call, sig: &Signature) -> Option<CursorSite<'a>> {
        let written: Vec<_> = call.positional_iter().collect();
        let (block_arg, before) = written.split_last()?;
        let operand = before.last()?;
        let is_expression = |shape: &SyntaxShape| match shape {
            SyntaxShape::Keyword(_, shape) => **shape == SyntaxShape::Any,
            shape => *shape == SyntaxShape::MathExpression,
        };
        let shape = |at: usize| sig.get_positional(at).map(|positional| &positional.shape);
        if *shape(before.len())? != SyntaxShape::Block
            || !is_expression(shape(before.len() - 1)?)
            || !matches!(block_arg.expr, Expr::Garbage)
            || self.bytes(block_arg.span).starts_with(b"{")
            || !block_arg.span.touches(self.at)
        {
            return None;
        }
        let lhs = match &operand.expr {
            Expr::Keyword(keyword) => &keyword.expr,
            _ => operand,
        };
        is_read(self.ws, lhs).then(|| self.here(block_arg.span, Wants::Operator { lhs }))
    }
    fn check_match(self, path: &[(Role, &'a Expression)]) -> Option<CursorSite<'a>> {
        let (call, match_idx, match_block, arms) =
            path.iter().enumerate().rev().find_map(|(idx, (_, expr))| {
                let Expr::Call(call) = &expr.expr else {
                    return None;
                };
                let decl = self.ws.get_decl(call.decl_id);
                if decl.command_type() != CommandType::Keyword || decl.name() != "match" {
                    return None;
                }
                let mb = call.positional_iter().nth(1)?;
                let Expr::MatchBlock(arms) = &mb.expr else {
                    return None;
                };
                let rel = path[idx + 1..]
                    .iter()
                    .position(|(_, c)| std::ptr::eq(*c, mb))?;
                Some((call.as_ref(), idx + 1 + rel, mb, arms.as_slice()))
            })?;
        if match_idx + 1 < path.len() {
            return None;
        }
        if let Some(term) = arms
            .iter()
            .flat_map(|arm| {
                let body = Some(&arm.body).filter(|b| {
                    arm.guard
                        .as_ref()
                        .is_none_or(|g| b.span.start >= g.span.end)
                });
                [arm.guard.as_deref(), body]
            })
            .flatten()
            .rfind(|term| term.span.end <= self.at)
        {
            // What follows the term on its line goes on with it: an operator, which the parser
            // drops from an arm while it is a word that names none, and is typed against the
            // cursor. A separator or a bracket ends the arm.
            let gap = self.bytes(Span::new(term.span.end, self.at));
            let of_a_word = |b: &&u8| !b.is_ascii_whitespace() && !b",|{}()[]'\"`".contains(*b);
            let typed = gap.iter().rev().take_while(of_a_word).count();
            let unwrapped = unwrap_collect(term);
            if gap[..gap.len() - typed].iter().copied().all(is_blank) {
                match &unwrapped.expr {
                    Expr::Call(inner) if typed == 0 => {
                        return Some(self.analyze_call(inner, term.span));
                    }
                    Expr::ExternalCall(h, a) if typed == 0 => {
                        return Some(self.analyze_external(term, h, a));
                    }
                    Expr::Call(_) | Expr::ExternalCall(..) => {}
                    _ => {
                        if let Some(wants) = after_operand(self.ws, unwrapped, false) {
                            return Some(self.here(Span::new(self.at - typed, self.at), wants));
                        }
                    }
                }
            }
        }
        let scrutinee = call.positional_iter().next()?;
        let raw_before = self.bytes(Span::new(match_block.span.start.min(self.at), self.at));
        let (mut depth, mut begins, mut in_result, mut invalid) = (0usize, 0usize, false, false);
        let in_quote = walk_unquoted(raw_before, |idx, b| {
            match b {
                b'{' | b'[' | b'(' => {
                    depth += 1;
                    if depth == 1 {
                        (begins, in_result) = (idx + 1, false);
                    }
                }
                b'}' | b']' | b')' => match depth.checked_sub(1) {
                    Some(d) => depth = d,
                    None => {
                        invalid = true;
                        return ControlFlow::Break(());
                    }
                },
                b',' | b'\n' | b';' if depth == 1 => (begins, in_result) = (idx + 1, false),
                b'|' if depth == 1 && !in_result => (begins, in_result) = (idx + 1, false),
                b'>' if depth == 1 && raw_before[..idx].ends_with(b"=") => in_result = true,
                _ => {}
            }
            ControlFlow::Continue(())
        });
        if invalid || in_quote || depth != 1 {
            return None;
        }
        if in_result {
            return Some(self.point(Wants::Literal));
        }
        let tail_bytes = raw_before.get(begins..)?;
        let typed_bytes = std::str::from_utf8(tail_bytes).ok().map_or_else(
            || tail_bytes.trim_ascii_start(),
            |s| s.trim_start().as_bytes(),
        );
        let typed = String::from_utf8_lossy(typed_bytes).into_owned();
        if typed.contains(char::is_whitespace) {
            return Some(self.point(Wants::Literal));
        }
        let rest_len = self
            .bytes(Span::new(self.at, match_block.span.end.max(self.at)))
            .iter()
            .take_while(|b| !b.is_ascii_whitespace() && !matches!(b, b',' | b'}' | b'|' | b'='))
            .count();
        let replace = Span::new(self.at - typed_bytes.len(), self.at + rest_len);
        let wants = if is_var_prefix(&typed) {
            Wants::Variable
        } else {
            Wants::Operand {
                lhs: scrutinee,
                op: Operator::Comparison(Comparison::Equal),
            }
        };
        Some(self.site(replace, typed, wants))
    }
    /// The site in the type of what `declaration` declares: the variable of a `let`, a `mut` or a
    /// `const`, or a parameter of a `def`. What is typed of one is read by its text, as the
    /// parser gives up on it until all of it is there.
    fn declared_type(self, declaration: &Expression) -> Option<CursorSite<'a>> {
        let written = self.bytes(Span::new(declaration.span.start, self.at));
        let written = written.strip_prefix(b"export ").unwrap_or(written);
        let keyword_end = written.iter().position(u8::is_ascii_whitespace)?;
        let (keyword, declared) = written.split_at(keyword_end);
        let declared = match keyword {
            b"let" | b"mut" | b"const" if !declared.contains(&b'=') => declared,
            b"def" => {
                let parameters = &declared[declared.iter().position(|b| *b == b'[')?..];
                // A colon in braces is that of a key in a record, the default of a parameter.
                let (mut brackets, mut braces) = (0usize, 0usize);
                walk_unquoted(parameters, |_, b| {
                    match b {
                        b'[' => brackets += 1,
                        b']' => brackets -= 1,
                        b'{' => braces += 1,
                        b'}' => braces = braces.saturating_sub(1),
                        _ => {}
                    }
                    match brackets {
                        0 => ControlFlow::Break(()),
                        _ => ControlFlow::Continue(()),
                    }
                });
                (brackets > 0 && braces == 0).then_some(parameters)?
            }
            _ => return None,
        };
        let (SpecPart::TypeName { .. }, typed) = spec_part(declared, false)? else {
            return None;
        };
        Some(self.here(
            Span::new(self.at - typed, self.at),
            Wants::Spec(SpecPart::TypeName { of_word: false }),
        ))
    }
    fn spec_site(self, path: &[(Role, &'a Expression)]) -> Option<CursorSite<'a>> {
        let (call_at, call) =
            path.iter()
                .enumerate()
                .rev()
                .find_map(|(idx, (_, e))| match &e.expr {
                    Expr::Call(call) => Some((idx, call)),
                    _ => None,
                })?;
        let name = self.ws.get_decl(call.decl_id).name();
        let (region, in_route) = match name.strip_prefix("export ").unwrap_or(name) {
            "extern" => {
                let leaf = path.last()?.1;
                let is_first = call
                    .positional_iter()
                    .next()
                    .is_some_and(|n| n.span == leaf.span);
                match &leaf.expr {
                    Expr::Signature(_) | Expr::ExternSignature(_) => (leaf.span, false),
                    Expr::String(_) | Expr::RawString(_) if is_first => (leaf.span, true),
                    Expr::Garbage if is_first && Quoted::whole(self.bytes(leaf.span)).is_some() => {
                        (leaf.span, true)
                    }
                    _ => return None,
                }
            }
            "type" => path[call_at + 1..]
                .iter()
                .find_map(|(_, e)| match &e.expr {
                    Expr::Keyword(kw) if kw.keyword.as_ref() == b"=" => Some((kw.expr.span, false)),
                    _ => None,
                })?,
            _ => return None,
        };
        if self.at < region.start || self.at > region.end {
            return None;
        }
        let before = self.bytes(Span::new(region.start, self.at));
        let (part, typed) = spec_part(before, in_route)?;
        let prefix = String::from_utf8_lossy(&before[before.len() - typed..]).into_owned();
        Some(self.site(
            Span::new(self.at - typed, self.at),
            prefix,
            Wants::Spec(part),
        ))
    }
}
/// The last element of `block` that ends before `at`, where nothing but blanks is between.
fn last_before<'a>(
    ws: &StateWorkingSet,
    block: &'a Block,
    at: usize,
) -> Option<(Role, &'a Expression)> {
    let gap = |(_, last): &(Role, &Expression)| ws.get_span_contents(Span::new(last.span.end, at));
    last_element(block, at).filter(|last| gap(last).iter().copied().all(is_blank))
}

/// Whether `byte` is between two words of one line. A `\r` that ends no line is a space to the
/// lexer.
fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r')
}

/// The last element of `block` that ends before `at`.
fn last_element(block: &Block, at: usize) -> Option<(Role, &Expression)> {
    let mut last: Option<(Role, &Expression)> = None;
    let _ = each_element(block, &mut |role, expr| {
        if expr.span.end <= at && last.is_none_or(|(_, prev)| expr.span.end >= prev.span.end) {
            last = Some((role, expr));
        }
        ControlFlow::<()>::Continue(())
    });
    last
}
/// What may follow `expression`, which ends before the cursor: an operand where its last
/// operator has none, and otherwise an operator, or in a condition the word that joins it to
/// the next. An operator binds by its precedence, to the last operand or to more of what is
/// left of it, so it is given all of `expression` to find its left-hand side in.
fn after_operand<'a>(
    ws: &'a StateWorkingSet,
    expression: &'a Expression,
    in_condition: bool,
) -> Option<Wants<'a>> {
    let expression = unwrap_collect_in(ws, expression);
    match &expression.expr {
        // The block of `else` or `catch` is the keyword's, and nothing operates on it.
        Expr::Keyword(kw) if matches!(kw.expr.expr, Expr::Block(_) | Expr::Closure(_)) => None,
        Expr::Keyword(kw) => after_operand(ws, &kw.expr, in_condition),
        _ => Some(match after_last_operand(ws, expression, in_condition)? {
            Wants::Operator { .. } => Wants::Operator { lhs: expression },
            wants => wants,
        }),
    }
}
/// What may follow the last operand of `expression`.
fn after_last_operand<'a>(
    ws: &'a StateWorkingSet,
    expression: &'a Expression,
    in_condition: bool,
) -> Option<Wants<'a>> {
    let expression = unwrap_collect_in(ws, expression);
    Some(match &expression.expr {
        Expr::BinaryOp(lhs, operator, rhs) => {
            if let Expr::BinaryOp(..) = rhs.expr
                && incomplete_trailing_op(ws, rhs).is_some()
            {
                return after_last_operand(ws, rhs, in_condition);
            }
            let op = expr_operator(ws, operator);
            match (op, &rhs.expr) {
                (Some(Operator::Assignment(_)), Expr::Garbage) => Wants::Variable,
                // An assignment binds loosest: what follows a value it assigns goes on with it.
                (Some(Operator::Assignment(_)), _) => {
                    return after_last_operand(ws, rhs, in_condition);
                }
                (_, Expr::Garbage) => match op {
                    Some(Operator::Boolean(_)) if in_condition => return None,
                    Some(Operator::Boolean(_)) => Wants::Literal,
                    None if is_file_redirection(ws.get_span_contents(operator.span), false) => {
                        Wants::Redirection
                    }
                    None => Wants::Literal,
                    Some(op) => Wants::Operand { lhs, op },
                },
                (Some(Operator::Comparison(_)), Expr::Int(_) | Expr::Float(_)) if in_condition => {
                    Wants::Unit {
                        number: rhs.span,
                        lhs: expression,
                    }
                }
                (Some(Operator::Comparison(_)), _) if in_condition => {
                    Wants::Connector { lhs: expression }
                }
                // Every other operator binds tighter than a boolean one, so the next operator is
                // one of the right-hand side.
                (Some(Operator::Boolean(_)), _) => match rhs.expr {
                    Expr::BinaryOp(..) | Expr::UnaryNot(_) => {
                        return after_last_operand(ws, rhs, in_condition);
                    }
                    _ => Wants::Operator { lhs: rhs },
                },
                // An operation whose operator is none is gone on with by nothing that is known.
                (None, _) => return None,
                _ => Wants::Operator { lhs: expression },
            }
        }
        Expr::Garbage if matches!(ws.get_span_contents(expression.span), b"not" | b"!") => {
            if in_condition {
                return None;
            }
            Wants::Literal
        }
        Expr::UnaryNot(inner) if matches!(inner.expr, Expr::Garbage) => Wants::Literal,
        Expr::UnaryNot(inner) if matches!(inner.expr, Expr::BinaryOp(..) | Expr::UnaryNot(_)) => {
            return after_last_operand(ws, inner, in_condition);
        }
        Expr::UnaryNot(_) if in_condition => Wants::Connector { lhs: expression },
        Expr::UnaryNot(_) => Wants::Operator { lhs: expression },
        expr if is_operator_lhs(expr) => Wants::Operator { lhs: expression },
        _ => return None,
    })
}
fn unwrap_collect(mut expr: &Expression) -> &Expression {
    while let Expr::Collect(_, inner) = &expr.expr {
        expr = inner;
    }
    expr
}
fn unwrap_collect_in<'a>(ws: &'a StateWorkingSet, mut expr: &'a Expression) -> &'a Expression {
    while let Expr::Collect(_, inner) = &expr.expr {
        match inner.expr {
            Expr::Subexpression(id) => {
                let last = ws
                    .get_block(id)
                    .pipelines
                    .last()
                    .and_then(|p| p.elements.last());
                let Some(last) = last else { return inner };
                expr = &last.expr;
            }
            _ => expr = inner,
        }
    }
    expr
}
/// The flag `flag` refers to in `sig`, keeping long/short identity.
pub fn find_flag<'a>(sig: &'a Signature, flag: FlagRef<'_>) -> Option<&'a Flag> {
    sig.flag(flag)
}
/// Flag ending the arguments before `cursor` that still awaits its value (`--flag ⌶`).
pub fn pending_flag_value<'a>(
    call: &'a Call,
    working_set: &StateWorkingSet,
    cursor: usize,
) -> Option<FlagRef<'a>> {
    let Argument::Named((long, short, value)) =
        call.arguments.iter().rfind(|a| a.span().end <= cursor)?
    else {
        return None;
    };
    if value
        .as_ref()
        .is_some_and(|v| !matches!(v.expr, Expr::Garbage) || v.span.start < v.span.end)
    {
        return None;
    }
    let flag = FlagRef::from_named(long, short.as_ref());
    let sig = working_set.get_decl_signature_shared(call.decl_id);
    find_flag(&sig, flag)?.arg.is_some().then_some(flag)
}
fn frames<'a>(
    ws: &'a StateWorkingSet,
    root: &'a Block,
    path: &[(Role, &'a Expression)],
) -> Vec<Frame<'a>> {
    let (mut block, mut out) = (root, Vec::new());
    for &(role, element) in path {
        if let Role::Pipeline {
            pipeline,
            element: index,
        } = role
        {
            out.push(Frame {
                block,
                element,
                pipeline,
                index,
            });
        }
        if let Expr::Block(id)
        | Expr::Closure(id)
        | Expr::Subexpression(id)
        | Expr::RowCondition(id) = element.expr
        {
            block = ws.get_block(id).as_ref();
        }
    }
    out
}
/// The bracket of the innermost block on `path`, or `None` where it is the file.
fn opener_around(ws: &StateWorkingSet, path: &[(Role, &Expression)]) -> Option<Opener> {
    let (_, block) = path.iter().rev().find(|(_, element)| {
        matches!(
            element.expr,
            Expr::Block(_) | Expr::Closure(_) | Expr::Subexpression(_)
        )
    })?;
    ws.get_span_contents(block.span)
        .first()
        .copied()
        .and_then(Opener::of)
}
fn condition_of<'a>(path: &[(Role, &'a Expression)]) -> Option<(&'a Call, usize)> {
    (0..path.len().saturating_sub(1)).rev().find_map(|idx| {
        let (Expr::Call(call), (Role::CallArg(arg), argument)) = (&path[idx].1.expr, path[idx + 1])
        else {
            return None;
        };
        let calls_within = path[idx + 2..]
            .iter()
            .any(|(_, inner)| matches!(inner.expr, Expr::Call(_) | Expr::ExternalCall(..)));
        (matches!(argument.expr, Expr::RowCondition(_)) && !calls_within)
            .then(|| (call.as_ref(), call.positionals_before(arg)))
    })
}
/// Whether the commands that `word` names go on with another word.
pub fn has_subcommands(ws: &StateWorkingSet, word: &[u8]) -> bool {
    !subcommands(ws, word).is_empty()
}
/// The words that go on from `command` to its subcommands, as `sum` does from `math`.
pub fn subcommands(ws: &StateWorkingSet, command: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    ws.traverse_commands(|name, _| {
        let rest = (name.strip_prefix(command)).and_then(|rest| rest.strip_prefix(b" "));
        if let Some(word) = rest.and_then(|rest| rest.split(|&byte| byte == b' ').next()) {
            found.push(String::from_utf8_lossy(word).into_owned());
        }
    });
    found
}
/// The operator of the redirection that ends `block` without a target, as `o>` in `ls o>`.
fn untargeted_redirection(block: &Block) -> Option<Span> {
    let targets = match block
        .pipelines
        .last()?
        .elements
        .last()?
        .redirection
        .as_ref()?
    {
        PipelineRedirection::Single { target, .. } => [Some(target), None],
        PipelineRedirection::Separate { out, err } => [Some(out), Some(err)],
    };
    targets
        .into_iter()
        .flatten()
        .find_map(|target| match target {
            RedirectionTarget::Incomplete { span } => Some(*span),
            _ => None,
        })
}

fn redirection_owner<'a>(block: &'a Block, target: &Expression) -> Option<(Role, &'a Expression)> {
    for (p, pipeline) in block.pipelines.iter().enumerate() {
        for (e, pe) in pipeline.elements.iter().enumerate() {
            let owns = match pe.redirection.as_ref() {
                Some(PipelineRedirection::Single { target: rt, .. }) => {
                    rt.expr().is_some_and(|ex| std::ptr::eq(ex, target))
                }
                Some(PipelineRedirection::Separate { out, err }) => {
                    out.expr().is_some_and(|ex| std::ptr::eq(ex, target))
                        || err.expr().is_some_and(|ex| std::ptr::eq(ex, target))
                }
                None => false,
            };
            if owns {
                return Some((
                    Role::Pipeline {
                        pipeline: p,
                        element: e,
                    },
                    &pe.expr,
                ));
            }
        }
    }
    None
}
/// The first two words written in `span`.
fn first_two_words(ws: &StateWorkingSet, span: Span) -> Option<(Span, Option<Span>)> {
    let (words, _) = lex(ws.get_span_contents(span), span.start, &[], &[], true);
    let mut items = (words.into_iter())
        .filter(|word| word.contents == TokenContents::Item)
        .map(|word| word.span);
    Some((items.next()?, items.next()))
}

fn command_group_active(ws: &StateWorkingSet, span: Span, at: usize) -> Option<usize> {
    let (first, second) = first_two_words(ws, span)?;
    let word = ws.get_span_contents(first);
    let is_kw = ws
        .find_decl(word)
        .is_some_and(|id| ws.get_decl(id).command_type() == CommandType::Keyword);
    if !(matches!(word, b"export" | b"overlay") || (is_kw && has_subcommands(ws, word))) {
        return None;
    }
    if let Some(sec) = second
        && at > sec.end
        && !has_subcommands(ws, ws.get_span_contents(Span::new(first.start, sec.end)))
    {
        return None;
    }
    Some(first.end)
}
fn keyword_word_end(ws: &StateWorkingSet, span: Span) -> Option<usize> {
    let (first, _) = first_two_words(ws, span)?;
    let id = ws.find_decl(ws.get_span_contents(first))?;
    (ws.get_decl(id).command_type() == CommandType::Keyword).then_some(first.end)
}
fn is_command_group_call(ws: &StateWorkingSet, call: &Call, sig: &Signature) -> bool {
    let decl = ws.get_decl(call.decl_id);
    decl.command_type() == CommandType::Keyword
        && sig.required_positional.is_empty()
        && sig.optional_positional.is_empty()
        && sig.rest_positional.is_none()
        && !sig.allows_unknown_args
        && (matches!(decl.name(), "export" | "overlay")
            || has_subcommands(ws, decl.name().as_bytes()))
}
fn is_file_redirection(token: &[u8], allow_bare: bool) -> bool {
    if token == b"2>" {
        return true;
    }
    let Some(stream) = token
        .strip_suffix(b">>")
        .or_else(|| token.strip_suffix(b">"))
    else {
        return false;
    };
    matches!(
        stream,
        b"o" | b"out" | b"e" | b"err" | b"o+e" | b"out+err" | b"e+o" | b"err+out"
    ) || (allow_bare && stream.is_empty())
}
fn incomplete_trailing_op<'a>(
    ws: &StateWorkingSet,
    expr: &'a Expression,
) -> Option<(&'a Expression, Operator)> {
    let expr = unwrap_collect(expr);
    match &expr.expr {
        Expr::BinaryOp(lhs, op_expr, rhs) => {
            if matches!(rhs.expr, Expr::Garbage) && rhs.span.start == rhs.span.end {
                Some((lhs, expr_operator(ws, op_expr)?))
            } else {
                incomplete_trailing_op(ws, rhs)
            }
        }
        _ => None,
    }
}
fn is_operator_lhs(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Subexpression(_)
            | Expr::Block(_)
            | Expr::Closure(_)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Binary(_)
            | Expr::Bool(_)
            | Expr::Nothing
            | Expr::String(_)
            | Expr::RawString(_)
            | Expr::StringInterpolation(_)
            | Expr::GlobInterpolation(..)
            | Expr::DateTime(_)
            | Expr::ValueWithUnit(_)
            | Expr::Range(_)
            | Expr::FullCellPath(_)
            | Expr::CellPath(_)
            | Expr::Var(_)
            | Expr::List(_)
            | Expr::Record(_)
            | Expr::Table(_)
            | Expr::UnaryMinus(_)
    )
}
/// Whether `word` is a string that nothing closes.
fn is_unclosed_bytes(word: &[u8]) -> bool {
    Quoted::whole(word).is_some_and(|quoted| !quoted.closed)
}
fn is_unclosed_string(ws: &StateWorkingSet, expr: &Expression) -> bool {
    let text = ws.get_span_contents(expr.span);
    matches!(
        expr.expr,
        Expr::String(_) | Expr::RawString(_) | Expr::Garbage
    ) && is_unclosed_bytes(text)
}
fn record_key_name(ws: &StateWorkingSet, expr: &Expression) -> Option<String> {
    if let Some(s) = expr.as_string() {
        return Some(s);
    }
    if matches!(expr.expr, Expr::Garbage) {
        let raw = ws.get_span_contents(expr.span).trim_ascii();
        let raw = raw.strip_suffix(b":").unwrap_or(raw).trim_ascii();
        if raw.is_empty() {
            return None;
        }
        let s = std::str::from_utf8(raw).ok()?;
        return Some(s.trim_matches(['\'', '"', '`']).to_owned());
    }
    None
}
fn spec_part(before: &[u8], in_route: bool) -> Option<(SpecPart, usize)> {
    let is_word = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'$');
    let tail_words = |slice: &[u8]| slice.iter().rev().take_while(|b| is_word(b)).count();
    let typed = tail_words(before);
    let start = before.len() - typed;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    if in_route {
        if let Some(open) = before.iter().rposition(|&b| b == b'<')
            && !before[open..].contains(&b'>')
        {
            return spec_part(&before[open + 1..], false);
        }
        let written = &before[..start];
        let written = Quoted::whole(written).map_or(written, |quoted| quoted.body);
        let is_flag = before[start..].starts_with(b"-")
            && written.last().is_some_and(u8::is_ascii_whitespace);
        let parent: Vec<&[u8]> = written
            .split(u8::is_ascii_whitespace)
            .filter(|w| !w.is_empty())
            .take_while(|w| !w.starts_with(b"-"))
            .collect();
        return (is_flag && !parent.is_empty()).then(|| {
            (
                SpecPart::RouteFlag {
                    parent: text(&parent.join(&b' ')),
                },
                typed,
            )
        });
    }
    if walk_unquoted(&before[..start], |_, _| ControlFlow::Continue(())) {
        return None;
    }
    let source_before = |end: usize| -> Option<String> {
        let len = tail_words(&before[..end]);
        let s = end - len;
        (len > 0 && s > 0 && before[s - 1] == b'@').then(|| text(&before[s..end]))
    };
    match before[..start].last() {
        Some(b'@') => return Some((SpecPart::CompleterSource, typed)),
        Some(b'.') => {
            return Some((
                SpecPart::CompleterColumn {
                    source: source_before(start - 1)?,
                },
                typed,
            ));
        }
        _ => {}
    }
    let (mut depth, mut unclosed_paren) = (0usize, None);
    for (i, &b) in before[..start].iter().enumerate().rev() {
        match b {
            b')' => depth += 1,
            b'(' if depth == 0 => {
                unclosed_paren = Some(i);
                break;
            }
            b'(' => depth -= 1,
            b'[' | b']' | b'|' => break,
            _ => {}
        }
    }
    if let Some((open, source)) = unclosed_paren.and_then(|open| {
        let col_len = tail_words(&before[..open]);
        let src_end = (open - col_len)
            .checked_sub(1)
            .filter(|&d| col_len > 0 && before[d] == b'.')
            .unwrap_or(open);
        Some((open, source_before(src_end)?))
    }) {
        let seg = before[open + 1..start]
            .rsplit(|&b| b == b',')
            .next()
            .unwrap_or(&before[open + 1..start]);
        return Some(match seg.iter().position(|&b| b == b':') {
            Some(c) => {
                let key = text(seg[..c].trim_ascii());
                (SpecPart::CompleterFilterValue { source, key }, typed)
            }
            None => (SpecPart::CompleterFilterKey { source }, typed),
        });
    }
    matches!(before[..start].trim_ascii_end().last(), Some(b':' | b'<'))
        .then_some((SpecPart::TypeName { of_word: true }, typed))
}
/// Extract [`Atom`]s and `(atoms, hole, typed_in_hole)` for an [`Expr::ExternalCall`] at `cursor`.
pub fn external_atoms<'a>(
    working_set: &'a StateWorkingSet,
    head: &'a Expression,
    args: &'a [ExternalArgument],
    cursor: usize,
    base: usize,
) -> (Vec<Atom<'a>>, usize, usize) {
    locate_hole_in(
        Some(working_set),
        external_words(working_set, head, args, base),
        cursor,
        base,
    )
}
/// Words of an [`Expr::ExternalCall`] as [`Atom`]s with spans relative to `base`.
pub fn external_words<'a>(
    working_set: &'a StateWorkingSet,
    head: &'a Expression,
    args: &'a [ExternalArgument],
    base: usize,
) -> Vec<Atom<'a>> {
    let mut atoms = Vec::with_capacity(args.len() + 2);
    atoms.push(expr_to_atom(working_set, head, false, base));
    for arg in args {
        match arg {
            ExternalArgument::Regular(e) => atoms.push(expr_to_atom(working_set, e, false, base)),
            ExternalArgument::Spread(e) => atoms.push(expr_to_atom(working_set, e, true, base)),
        }
    }
    atoms
}
/// Words right of the cursor (`after`, starting at byte `at`) that continue the current call.
pub fn trailing_atoms(after: &str, at: usize) -> Vec<Atom<'_>> {
    let (mut depth, mut end) = (0usize, after.len());
    walk_unquoted(after.as_bytes(), |idx, b| {
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth == 0 => {
                end = idx;
                return ControlFlow::Break(());
            }
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
        ControlFlow::Continue(())
    });
    let after = &after[..end];
    let (tokens, _) = lex(after.as_bytes(), 0, &[], &[], true);
    let mut atoms = Vec::new();
    for token in tokens {
        if token.contents != TokenContents::Item {
            break;
        }
        if token.span.start == 0 {
            continue;
        }
        let Some(text) = after.get(token.span.start..token.span.end) else {
            continue;
        };
        let span = at + token.span.start..at + token.span.end;
        let atom = decode_quoted_token(text, None, span.clone(), true, false)
            .unwrap_or_else(|| Atom::bare(text, span));
        atoms.push(atom);
    }
    atoms
}
/// Extract [`Atom`]s and `(atoms, hole, typed_in_hole)` for an internal [`Call`] at `cursor`.
pub fn native_atoms<'a>(
    working_set: &'a StateWorkingSet,
    call: &'a Call,
    cursor: usize,
    base: usize,
) -> (Vec<Atom<'a>>, usize, usize) {
    locate_hole_in(
        Some(working_set),
        native_words(working_set, call, base),
        cursor,
        base,
    )
}
/// Words of an internal [`Call`] as [`Atom`]s, splitting multi-word command heads (`git checkout`).
pub fn native_words<'a>(
    working_set: &'a StateWorkingSet,
    call: &'a Call,
    base: usize,
) -> Vec<Atom<'a>> {
    call_words(working_set, command_words(working_set, call), call, base)
}
/// The words that name the command of `call`, each where it is written. A name that is not that
/// command's own, an alias of it, stands for the words of its name: they are written at its start,
/// and the last of them is all of it.
pub(crate) fn command_words<'a>(
    working_set: &'a StateWorkingSet,
    call: &Call,
) -> Vec<Spanned<&'a str>> {
    let start = call.head.start;
    let written = std::str::from_utf8(working_set.get_span_contents(call.head)).unwrap_or_default();
    let named = Vec::from_iter(written.split_whitespace()).join(" ");
    let is_own_name = working_set.find_decl(named.as_bytes()) == Some(call.decl_id);
    let declared = working_set
        .find_decl_name(call.decl_id)
        .and_then(|b| std::str::from_utf8(b).ok())
        .or_else(|| Some(working_set.get_decl(call.decl_id).name()).filter(|&n| n != "main"));
    let Some(name) = declared.filter(|&name| !is_own_name && name != named) else {
        let mut end = 0;
        return (written.split_whitespace())
            .map(|word| {
                let at = end + written[end..].find(word).unwrap_or_default();
                end = at + word.len();
                word.into_spanned(Span::new(start + at, start + end))
            })
            .collect();
    };
    let mut words: Vec<_> = (name.split_whitespace())
        .map(|word| word.into_spanned(Span::new(start, start)))
        .collect();
    if let Some(last) = words.last_mut() {
        last.span = call.head;
    }
    words
}
/// Words of `call` as [`Atom`]s: those of its `command`, and its arguments.
pub(crate) fn call_words<'a>(
    working_set: &'a StateWorkingSet,
    command: impl IntoIterator<Item = Spanned<&'a str>>,
    call: &'a Call,
    base: usize,
) -> Vec<Atom<'a>> {
    let place = |span: Span| span.start.saturating_sub(base)..span.end.saturating_sub(base);
    let mut atoms = Vec::with_capacity(call.arguments.len() + 3);
    atoms.extend((command.into_iter()).map(|word| Atom::bare(word.item, place(word.span))));
    if atoms.is_empty() {
        atoms.push(Atom {
            text: None,
            spread: false,
            span: place(call.head),
            inner: None,
            quoting: Quoting::Bare,
            script: None,
        });
    }
    let mut last_flag_span: Option<Span> = None;
    for arg in &call.arguments {
        match arg {
            Argument::Named((long, short, val)) => {
                let fspan = short
                    .as_ref()
                    .filter(|_| long.item.is_empty())
                    .unwrap_or(long)
                    .span;
                if last_flag_span != Some(fspan) {
                    last_flag_span = Some(fspan);
                    let on_line = fspan.within_text(base);
                    let text = std::str::from_utf8(working_set.get_span_contents(fspan)).ok();
                    atoms.push(Atom {
                        text,
                        spread: false,
                        span: on_line.clone().unwrap_or_default(),
                        inner: on_line.filter(|_| text.is_some()),
                        quoting: Quoting::Bare,
                        script: None,
                    });
                }
                if let Some(v) = val
                    && v.span.start >= fspan.end
                {
                    atoms.push(expr_to_atom(working_set, v, false, base));
                }
            }
            Argument::Positional(e) | Argument::Unknown(e) => {
                atoms.push(expr_to_atom(working_set, e, false, base));
            }
            Argument::Spread(e) => atoms.push(expr_to_atom(working_set, e, true, base)),
        }
    }
    if let Some(eoo) = call.end_of_options {
        let range = eoo.within_text(base).unwrap_or_default();
        if !atoms.iter().any(|a| a.span == range) {
            let pos = atoms
                .iter()
                .position(|a| a.span.start >= range.start)
                .unwrap_or(atoms.len());
            atoms.insert(pos, Atom::bare("--", range));
        }
    }
    atoms
}
fn decode_quoted_token<'a>(
    raw: &'a str,
    decoded_str: Option<&'a str>,
    span: Range<usize>,
    in_line: bool,
    allow_unclosed: bool,
) -> Option<Atom<'a>> {
    let quoted = Quoted::whole(raw.as_bytes()).filter(|quoted| quoted.closed || allow_unclosed)?;
    let body_range = quoted.body_range();
    let body = raw.get(body_range.clone())?;
    let escaped = quoted.quote == b'"' && body.contains('\\');
    Some(Atom {
        text: if escaped { decoded_str } else { Some(body) },
        spread: false,
        inner: (in_line && !escaped)
            .then(|| span.start + body_range.start..span.start + body_range.end),
        span,
        quoting: match quoted.quote {
            b'"' => Quoting::Double,
            b'`' => Quoting::Bare,
            _ => Quoting::Single,
        },
        script: None,
    })
}
fn expr_to_atom<'a>(
    ws: &'a StateWorkingSet,
    expr: &'a Expression,
    spread: bool,
    base: usize,
) -> Atom<'a> {
    let on_line = expr.span.within_text(base);
    let span = on_line.clone().unwrap_or_default();
    let is_static = matches!(
        expr.expr,
        Expr::String(_)
            | Expr::RawString(_)
            | Expr::GlobPattern(..)
            | Expr::Filepath(..)
            | Expr::Directory(..)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Bool(_)
            | Expr::Garbage
    );
    let Some(raw) = std::str::from_utf8(ws.get_span_contents(expr.span))
        .ok()
        .filter(|_| is_static)
    else {
        return Atom {
            text: None,
            spread,
            span,
            inner: None,
            quoting: Quoting::Bare,
            script: None,
        };
    };
    let decoded = match &expr.expr {
        Expr::String(s)
        | Expr::RawString(s)
        | Expr::Filepath(s, _)
        | Expr::Directory(s, _)
        | Expr::GlobPattern(s, _) => Some(s.as_str()),
        _ => None,
    };
    if let Some(mut atom) = decode_quoted_token(raw, decoded, span.clone(), on_line.is_some(), true)
    {
        atom.spread = spread;
        return atom;
    }
    Atom {
        text: Some(raw),
        spread,
        inner: on_line,
        span,
        quoting: Quoting::Bare,
        script: None,
    }
}
fn locate_hole_in<'a>(
    ws: Option<&StateWorkingSet>,
    mut atoms: Vec<Atom<'a>>,
    cursor: usize,
    base: usize,
) -> (Vec<Atom<'a>>, usize, usize) {
    let rel = cursor.saturating_sub(base);
    for (i, atom) in atoms.iter().enumerate() {
        if atom.span.start <= rel && rel <= atom.span.end {
            let typed = if let Some(inn) = atom.inner.as_ref() {
                rel.max(inn.start).min(inn.end.max(inn.start)) - inn.start
            } else if atom.quoting == Quoting::Double
                && let (Some(ws), Some(text)) = (ws, atom.text)
                && rel > atom.span.start
            {
                let full_span = Span::new(base + atom.span.start, base + atom.span.end);
                let full_raw = ws.get_span_contents(full_span);
                let closed = !is_unclosed_bytes(full_raw);
                let raw_end = if closed && rel == atom.span.end {
                    atom.span.end.saturating_sub(1)
                } else {
                    rel
                };
                if raw_end <= atom.span.start + 1 {
                    0
                } else {
                    let prefix_span = Span::new(base + atom.span.start + 1, base + raw_end);
                    let (decoded_prefix, _) =
                        unescape_string(ws.get_span_contents(prefix_span), prefix_span);
                    text.floor_char_boundary(decoded_prefix.len().min(text.len()))
                }
            } else {
                0
            };
            return (atoms, i, typed);
        }
    }
    let insert_at = atoms
        .iter()
        .position(|a| a.span.start > rel)
        .unwrap_or(atoms.len());
    atoms.insert(insert_at, Atom::bare("", rel..rel));
    (atoms, insert_at, 0)
}
/// Lexer tokens of `src` (excluding comments and line endings) with their byte ranges.
pub fn words(src: &[u8]) -> Vec<(Range<usize>, &[u8])> {
    let (tokens, _) = lex(src, 0, &[], &[], true);
    tokens
        .into_iter()
        .filter(|t| !matches!(t.contents, TokenContents::Comment | TokenContents::Eol))
        .filter_map(|t| {
            let range = t.span.start..t.span.end;
            Some((range.clone(), src.get(range)?))
        })
        .collect()
}
/// Byte ranges of `<placeholder>` words in `src` (excluding generic type params like `list<int>`),
/// in strings as well.
pub fn placeholders(src: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    Placeholders::of(src).map(|(range, _)| range)
}

/// The `<placeholder>` word of `src` that `cursor` is in or at an end of, where it is not in a
/// string: one in a string is text. The text is read no further than the cursor's word.
pub fn placeholder_at(src: &str, cursor: usize) -> Option<Range<usize>> {
    let mut before = Placeholders::of(src).take_while(|(range, _)| range.start <= cursor);
    let (found, quoted) = before.find(|(range, _)| cursor <= range.end)?;
    (!quoted).then_some(found)
}

/// The `<placeholder>` words of a text, each with whether it is in a string, read in one pass
/// that follows its quotes as the lexer does.
struct Placeholders<'a> {
    chars: std::str::CharIndices<'a>,
    /// The character before the one read next.
    before: Option<char>,
    /// Where the `<` of the word being read is, and whether it is in a string.
    open: Option<(usize, bool)>,
    /// The quote of the string being read, and whether the character after is escaped.
    quote: Option<(char, bool)>,
}

impl<'a> Placeholders<'a> {
    fn of(src: &'a str) -> Self {
        Self {
            chars: src.char_indices(),
            before: None,
            open: None,
            quote: None,
        }
    }
}

impl Iterator for Placeholders<'_> {
    type Item = (Range<usize>, bool);

    fn next(&mut self) -> Option<Self::Item> {
        for (at, c) in self.chars.by_ref() {
            let before = self.before.replace(c);
            let quoted = self.quote.is_some();
            self.quote = match self.quote {
                Some((quote, true)) => Some((quote, false)),
                Some((quote, false)) if c == quote => None,
                Some((quote, false)) => Some((quote, quote == '"' && c == '\\')),
                None if matches!(c, '"' | '\'' | '`') => Some((c, false)),
                None => None,
            };
            match c {
                '<' => {
                    let starts_word = before.is_none_or(|b| !b.is_alphanumeric() && b != '_');
                    self.open = starts_word.then_some((at, quoted));
                }
                '>' => match self.open.take() {
                    Some((start, quoted)) if at > start + 1 => {
                        return Some((start..at + 1, quoted));
                    }
                    _ => {}
                },
                c if c.is_alphanumeric() || matches!(c, '_' | '-') => {}
                _ => self.open = None,
            }
        }
        None
    }
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use nu_protocol::{
        PipelineData, ShellError,
        engine::{Call as EngineCall, Command, EngineState, Stack},
    };
    use rstest::rstest;

    #[derive(Clone)]
    struct StubCmd(&'static str, Signature, CommandType);

    impl Command for StubCmd {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            ""
        }
        fn signature(&self) -> Signature {
            self.1.clone()
        }
        fn command_type(&self) -> CommandType {
            self.2
        }
        fn run(
            &self,
            _: &EngineState,
            _: &mut Stack,
            _: &EngineCall,
            _: PipelineData,
        ) -> Result<PipelineData, ShellError> {
            unimplemented!()
        }
    }

    /// A minimal engine for these tests.
    pub(crate) fn test_engine() -> EngineState {
        let mut engine = EngineState::new();
        let mut ws = StateWorkingSet::new(&engine);
        let kw = |b: &[u8], s: SyntaxShape| SyntaxShape::Keyword(b.to_vec(), Box::new(s));
        let ext_sig = |n: &'static str| {
            Signature::build(n)
                .required("def_name", SyntaxShape::String, "")
                .required("params", SyntaxShape::ExternalSignature, "")
                .switch("strict", "", None)
        };
        let type_sig = |n: &'static str| {
            Signature::build(n)
                .required("name", SyntaxShape::String, "")
                .required("type", kw(b"=", SyntaxShape::String), "")
        };
        let else_sh = kw(
            b"else",
            SyntaxShape::OneOf(vec![SyntaxShape::Block, SyntaxShape::Expression]),
        );
        let let_sig = Signature::build("let")
            .required("var_name", SyntaxShape::VarWithOptType, "")
            .required("initial_value", kw(b"=", SyntaxShape::MathExpression), "");
        let if_sig = Signature::build("if")
            .required("cond", SyntaxShape::MathExpression, "")
            .required("then_block", SyntaxShape::Block, "")
            .optional("else_expression", else_sh, "");
        let while_sig = Signature::build("while")
            .required("cond", SyntaxShape::MathExpression, "")
            .required("block", SyntaxShape::Block, "");
        let match_sig = Signature::build("match")
            .required("val", SyntaxShape::Any, "")
            .required("match_block", SyntaxShape::MatchBlock, "");
        let def_sig = Signature::build("def")
            .required("def_name", SyntaxShape::String, "")
            .required("params", SyntaxShape::Signature, "")
            .required("block", SyntaxShape::Closure(None), "")
            .switch("env", "", None)
            .switch("wrapped", "", None);
        let mod_sh = SyntaxShape::OneOf(vec![SyntaxShape::String, SyntaxShape::Nothing]);
        let use_sig = Signature::build("use").required("module", mod_sh, "").rest(
            "members",
            SyntaxShape::Any,
            "",
        );
        let ov_use = Signature::build("overlay use").required("name", SyntaxShape::String, "");
        let where_sig = Signature::build("where").required("cond", SyntaxShape::RowCondition, "");
        let ls_sig = Signature::build("ls").optional("pattern", SyntaxShape::GlobPattern, "");
        for (name, sig, kind) in [
            ("export", Signature::build("export"), CommandType::Keyword),
            (
                "export def",
                Signature::build("export def"),
                CommandType::Keyword,
            ),
            ("overlay", Signature::build("overlay"), CommandType::Keyword),
            ("overlay use", ov_use, CommandType::Keyword),
            ("let", let_sig, CommandType::Keyword),
            ("if", if_sig, CommandType::Keyword),
            ("while", while_sig, CommandType::Keyword),
            ("match", match_sig, CommandType::Keyword),
            ("where", where_sig, CommandType::Builtin),
            ("ls", ls_sig, CommandType::Builtin),
            ("extern", ext_sig("extern"), CommandType::Keyword),
            (
                "export extern",
                ext_sig("export extern"),
                CommandType::Keyword,
            ),
            ("type", type_sig("type"), CommandType::Keyword),
            ("export type", type_sig("export type"), CommandType::Keyword),
            ("def", def_sig, CommandType::Keyword),
            ("use", use_sig, CommandType::Keyword),
        ] {
            ws.add_decl(Box::new(StubCmd(name, sig, kind)));
        }
        engine.merge_delta(ws.render()).expect("merge test decls");
        engine
    }

    /// What a test expects the cursor to want.
    #[derive(Debug)]
    enum Expect {
        /// A command of `scope`, with what is written of it.
        Cmd(&'static str, CommandScope),
        /// An operator after the operand written so.
        Op(&'static str),
        /// The other side of a comparison of the operand written so, and whether it is in a
        /// condition.
        Cmp(&'static str, Comparison, &'static str, bool),
        /// The positional at this index of the command.
        Arg(&'static str, usize),
        Var(&'static str),
        Type(&'static str),
        RowCond,
        Redir,
        Lit,
        CellPath,
        Ext,
    }

    /// Parses `line`, written with `⌶` where the cursor is, and hands `check` the site there.
    fn at<R>(line: &str, check: impl FnOnce(&StateWorkingSet, &CursorSite, Span) -> R) -> R {
        let engine = test_engine();
        let mut ws = StateWorkingSet::new(&engine);
        let (before, after) = line.split_once('⌶').unwrap_or((line, ""));
        let src = format!("{before}{after}");
        let base = ws.next_span_start();
        let block = crate::parse(&mut ws, None, src.as_bytes(), false);
        let text = Span::new(base, base + src.len());
        check(&ws, &analyze(&ws, &block, text, base + before.len()), text)
    }

    /// A group the parse gave up on is read again as a value of its own: the innermost one that
    /// is code, ending at the cursor. A group the parse read, or that is data, is not.
    #[rstest]
    #[case::in_a_flag_value("ls --exclude=(ls | get na", Some("(ls | get na"))]
    #[case::in_a_range("for x in 0..<($rows | len", Some("($rows | len"))]
    #[case::read_already("ls (ls | get na", None)]
    #[case::closed("ls (get a)", None)]
    #[case::data("ls [1, 2", None)]
    fn a_lost_group_is_read_again(#[case] line: &str, #[case] reread: Option<&str>) {
        let engine = test_engine();
        let mut ws = StateWorkingSet::new(&engine);
        let base = ws.next_span_start();
        let block = crate::parse(&mut ws, None, line.as_bytes(), false);
        let text = Span::new(base, base + line.len());
        let found = reread_open_groups(&mut ws, &block, text, text.end)
            .and_then(|block| block.span)
            .map(|span| String::from_utf8_lossy(ws.get_span_contents(span)).into_owned());
        assert_eq!(found.as_deref(), reread);
    }

    /// What the cursor wants, in lines that have gone wrong before.
    #[rstest]
    #[case::a_keyword_whole("export⌶", Expect::Cmd("export", CommandScope::All))]
    #[case::after_a_keyword("export ⌶", Expect::Cmd("export ", CommandScope::InternalsOnly))]
    #[case::the_word_after_a_keyword("export d⌶", Expect::Cmd("export d", CommandScope::InternalsOnly))]
    #[case::after_overlay("overlay ⌶", Expect::Cmd("overlay ", CommandScope::InternalsOnly))]
    #[case::the_word_after_overlay("overlay u⌶", Expect::Cmd("overlay u", CommandScope::InternalsOnly))]
    #[case::after_a_pipe_of_errors("ls e>| ⌶", Expect::Cmd("", CommandScope::All))]
    #[case::after_a_pipe_of_both("ls o+e>| ⌶", Expect::Cmd("", CommandScope::All))]
    #[case::after_a_redirection_and_a_pipe("^cmd err> /tmp/x | ⌶", Expect::Cmd("", CommandScope::All))]
    #[case::after_a_condition("let row = {type: 'file'}; if $row.type ⌶", Expect::Op("$row.type"))]
    #[case::after_not("let ok = true; while not $ok ⌶", Expect::Op("not $ok"))]
    #[case::after_and_not("let a = true; let b = false; if $a and not $b ⌶", Expect::Op("$a and not $b"))]
    #[case::after_a_bang_in_where("ls | where ! ⌶", Expect::Op("!"))]
    #[case::compared("let row = {type: 'file'}; if $row.type == ⌶", Expect::Cmp("$row.type", Comparison::Equal, "", false))]
    #[case::compared_and_typed("let row = {type: 'file'}; if $row.type == fi⌶", Expect::Cmp("$row.type", Comparison::Equal, "fi", false))]
    #[case::unequal("let row = {type: 'file'}; while $row.type != fi⌶", Expect::Cmp("$row.type", Comparison::NotEqual, "fi", false))]
    #[case::a_match_arm("let row = {type: 'file'}; match $row.type { ⌶", Expect::Cmp("$row.type", Comparison::Equal, "", false))]
    #[case::a_later_match_arm("let row = {type: 'file'}; match $row.type { a => 1, di⌶", Expect::Cmp("$row.type", Comparison::Equal, "di", false))]
    #[case::a_match_guard("let row = {type: 'file'}; match $row.type { 'dir' => 1, _ if $row.type == ⌶", Expect::Cmp("$row.type", Comparison::Equal, "", false))]
    #[case::a_column_compared_after_not("ls | where not type == ⌶", Expect::Cmp("type", Comparison::Equal, "", true))]
    #[case::a_column_in_a_list("ls | where type in [⌶", Expect::Cmp("type", Comparison::In, "", true))]
    #[case::a_column_in_a_longer_list("ls | where type not-in [file di⌶]", Expect::Cmp("type", Comparison::NotIn, "di", true))]
    #[case::a_column_compared("where size > ⌶", Expect::Cmp("size", Comparison::GreaterThan, "", true))]
    #[case::a_row_condition_after_not("ls | where not ⌶", Expect::RowCond)]
    #[case::a_row_condition_after_and("where size > 10 and ⌶", Expect::RowCond)]
    #[case::after_a_redirection("ls o> ⌶", Expect::Redir)]
    #[case::after_an_appending_redirection("^cmd e>> ⌶", Expect::Redir)]
    #[case::after_a_redirection_of_both("ls o+e> ⌶", Expect::Redir)]
    #[case::after_out("ls out> ⌶", Expect::Redir)]
    #[case::after_err("ls err> ⌶", Expect::Redir)]
    #[case::a_redirection_alone("o> ⌶", Expect::Redir)]
    #[case::an_appending_redirection_alone("e>> ⌶", Expect::Redir)]
    #[case::after_a_parenthesis("(ls) o> ⌶", Expect::Redir)]
    #[case::after_a_redirected_file("ls o> /tmp/x ⌶", Expect::Arg("ls", 0))]
    #[case::the_name_of_an_extern("export extern ⌶", Expect::Arg("export extern", 0))]
    #[case::a_where_in_an_interpolation(r#"$"($in | where ⌶""#, Expect::Arg("where", 0))]
    #[case::a_where_in_an_open_interpolation(r#"$"($in | where ⌶"#, Expect::Arg("where", 0))]
    #[case::a_where_in_an_argument(r#"^echo $"($in | where ⌶""#, Expect::Arg("where", 0))]
    #[case::after_not_alone("not ⌶", Expect::Lit)]
    #[case::after_a_bang("! ⌶", Expect::Lit)]
    #[case::after_if_not("if not ⌶", Expect::Lit)]
    #[case::a_string_that_is_assigned("$env.FOO = 'b⌶", Expect::Lit)]
    #[case::a_string_that_begins_a_statement("'foo'⌶", Expect::Lit)]
    #[case::a_string_that_a_block_gives("if true { 'none'⌶", Expect::Lit)]
    #[case::a_command_that_is_assigned("$env.FOO = fa⌶", Expect::Cmd("fa", CommandScope::InternalsOnly))]
    #[case::a_program_that_is_assigned("$env.FOO = ^fa⌶", Expect::Cmd("fa", CommandScope::ExternalsOnly))]
    #[case::piped_on_in_an_assignment("$env.FOO = ls | fa⌶", Expect::Cmd("fa", CommandScope::All))]
    #[case::a_program_that_is_bound("let x = fa⌶", Expect::Cmd("fa", CommandScope::All))]
    #[case::the_name_of_a_type("export type ⌶", Expect::Lit)]
    #[case::the_members_of_a_module("use mod.nu [⌶", Expect::Lit)]
    #[case::in_a_parenthesized_condition("let a = true; if ($a and ⌶", Expect::Lit)]
    #[case::in_a_parenthesized_row_condition("where ($a and ⌶", Expect::Lit)]
    #[case::the_result_of_a_match_arm("let x = 1; match $x { 1 => ⌶", Expect::Lit)]
    #[case::the_parameters_of_a_closure("{|row, ⌶", Expect::Lit)]
    #[case::in_an_unclosed_raw_string("r##'unclosed '#⌶", Expect::Lit)]
    #[case::a_variable("let ok = true; while not $o⌶", Expect::Var("$o"))]
    #[case::a_variable_redirected_to("ls o> $f⌶", Expect::Var("$f"))]
    #[case::the_type_of_a_parameter("{|row: in⌶", Expect::Type("in"))]
    #[case::the_type_of_a_variable("let x: ⌶", Expect::Type(""))]
    #[case::the_type_of_a_variable_typed("mut x: list<in⌶", Expect::Type("in"))]
    #[case::the_type_of_a_variable_that_is_set("let x: st⌶ = 'a'", Expect::Type("st"))]
    #[case::the_type_of_a_variable_in_a_block("do { let x: ⌶", Expect::Type(""))]
    #[case::the_type_of_what_def_takes("def foo [x: ⌶", Expect::Type(""))]
    #[case::the_type_of_what_def_takes_next("export def foo [x: int, --y: fi⌶] { }", Expect::Type("fi"))]
    #[case::a_column_of_a_parameter("{|row| $row.⌶", Expect::CellPath)]
    #[case::a_column_in_an_interpolation(r#"let x = {a: 1}; $"hello ($x.⌶""#, Expect::CellPath)]
    #[case::a_column_in_an_open_interpolation(r#"let x = {a: 1}; $"hello ($x.⌶"#, Expect::CellPath)]
    #[case::a_column_of_a_subexpression("(ls).⌶", Expect::CellPath)]
    #[case::a_column_of_a_subexpression_typed("(ls).na⌶", Expect::CellPath)]
    #[case::a_column_redirected_to("let x = {p: '/tmp/a'}; ls o> $x.⌶", Expect::CellPath)]
    #[case::a_program_in_parentheses("(git ⌶", Expect::Ext)]
    #[case::a_program_in_an_interpolation(r#"$"hello (git ⌶"#, Expect::Ext)]
    #[case::a_program_in_a_list("[ (git ⌶", Expect::Ext)]
    #[case::a_program_in_a_record("{ a: (git ⌶", Expect::Ext)]
    #[rustfmt::skip]
    fn the_cursor_wants(#[case] line: &str, #[case] expect: Expect) {
        at(line, |ws, site, _| {
            let text = |span: Span| String::from_utf8_lossy(ws.get_span_contents(span)).into_owned();
            match (&expect, &site.wants) {
                (Expect::Cmd(prefix, scope), Wants::Command { scope: wanted }) => {
                    assert_eq!((site.prefix.as_str(), wanted), (*prefix, scope));
                }
                (Expect::Op(written), Wants::Operator { lhs }) => assert_eq!(text(lhs.span), *written),
                (Expect::Cmp(written, cmp, prefix, in_condition), Wants::Operand { lhs, op }) => {
                    let found = (text(lhs.span), *op, site.prefix.as_str(), site.condition.is_some());
                    assert_eq!(found, (written.to_string(), Operator::Comparison(*cmp), *prefix, *in_condition));
                }
                (Expect::Arg(name, index), Wants::Call { call, slot, .. }) => {
                    assert_eq!((ws.get_decl(call.decl_id).name(), *slot), (*name, Slot::Positional(*index)));
                }
                (Expect::Var(prefix), Wants::Variable) | (Expect::Type(prefix), Wants::Spec(SpecPart::TypeName { of_word: false })) => {
                    assert_eq!(site.prefix, *prefix);
                }
                (Expect::RowCond, Wants::RowCondition { .. }) => assert!(site.condition.is_some()),
                (Expect::Redir, Wants::Redirection)
                | (Expect::Lit, Wants::Literal)
                | (Expect::CellPath, Wants::CellPath { .. })
                | (Expect::Ext, Wants::External { .. }) => {}
                (expect, wants) => panic!("expected {expect:?}, the cursor wants {wants:?}"),
            }
        });
    }

    /// A `?` that is not followed by a `.` ends no cell path.
    #[rstest]
    fn an_optional_member_alone_is_no_cell_path(
        #[values("let x = {a: 1}; $x?", "(ls)?", "let x = {a: 1}; $x.a?")] line: &str,
    ) {
        at(line, |_, site, _| {
            assert!(!matches!(site.wants, Wants::CellPath { .. }), "{site:?}")
        });
    }

    /// The keys of a record that are written are not offered again, and after a key's colon its
    /// value is wanted.
    #[rstest]
    #[case::nothing_yet("{ ⌶}", &[], "", Some(2..2))]
    #[case::a_second_key("{ a: 1, fo⌶", &["a"], "fo", Some(8..10))] // spellchecker:disable-line
    fn a_record_key_is_wanted(
        #[case] line: &str,
        #[case] written: &[&str],
        #[case] prefix: &str,
        #[case] replaced: Option<Range<usize>>,
    ) {
        at(line, |_, site, text| {
            let Wants::RecordKey { existing } = &site.wants else {
                panic!("{site:?}");
            };
            assert_eq!(existing, written);
            assert_eq!(site.prefix, prefix);
            let relative = site.replace.start - text.start..site.replace.end - text.start;
            assert!(
                replaced.is_none_or(|replaced| replaced == relative),
                "{relative:?}"
            );
        });
    }

    #[rstest]
    fn after_a_colon_the_value_of_its_key_is_wanted(
        #[values("{ a: ⌶", "{ a: ⌶}", "{ a:⌶}", "{ a:⌶")] line: &str,
    ) {
        at(line, |_, site, _| {
            assert!(
                matches!(&site.wants, Wants::RecordValue { key } if key == "a"),
                "{site:?}"
            );
            assert!(site.prefix.is_empty());
        });
    }

    /// Between the items of a list nothing is replaced: what is written stays.
    #[rstest]
    fn between_the_items_of_a_list_nothing_is_replaced(
        #[values("[ ⌶", "[ 1, ⌶", "[ 1, ⌶]")] line: &str,
    ) {
        at(line, |_, site, _| {
            assert!(matches!(site.wants, Wants::Literal) && site.prefix.is_empty());
            assert_eq!(site.replace, Span::point(site.at));
        });
    }

    /// The parts of an extern's declaration and of a type: a completer's name, its column and
    /// filter, a type, and a flag of a route.
    #[rstest]
    #[case::a_completer("[host: string@ho", false, Some((SpecPart::CompleterSource, 2)))]
    #[case::a_completer_of_a_module("[t: string@$mod", false, Some((SpecPart::CompleterSource, 4)))]
    #[case::a_column("[b: string@git-refs.na", false, Some((SpecPart::CompleterColumn { source: "git-refs".into() }, 2)))]
    #[case::a_column_of_a_variable("[b: string@$tbl.", false, Some((SpecPart::CompleterColumn { source: "$tbl".into() }, 0)))]
    #[case::a_filter_key("[b: string@git-refs.name(", false, Some((SpecPart::CompleterFilterKey { source: "git-refs".into() }, 0)))]
    #[case::a_second_filter_key("[b: string@refs(kind: x, st", false, Some((SpecPart::CompleterFilterKey { source: "refs".into() }, 2)))]
    #[case::a_filter_value("[b: string@git-refs.name(kind: br", false, Some((SpecPart::CompleterFilterValue { source: "git-refs".into(), key: "kind".into() }, 2)))]
    #[case::a_type("[host: st", false, Some((SpecPart::TypeName { of_word: true }, 2)))]
    #[case::a_type_of_a_list("[-J: list<", false, Some((SpecPart::TypeName { of_word: true }, 0)))]
    #[case::a_type_in_a_group("[(user: ", false, Some((SpecPart::TypeName { of_word: true }, 0)))]
    #[case::in_a_string(r#"[(user: string "@""#, false, None)]
    #[case::in_a_quoted_flag(r#"["-c:"#, false, None)]
    #[case::a_short_flag("[--long(-s", false, None)]
    #[case::a_name("[ho", false, None)]
    #[case::a_flag_of_a_route("\"iptables -", true, Some((SpecPart::RouteFlag { parent: "iptables".into() }, 1)))]
    #[case::a_later_flag_of_a_route("\"iptables -m state --st", true, Some((SpecPart::RouteFlag { parent: "iptables".into() }, 4)))]
    #[case::a_flag_of_a_raw_route("r#'iptables -", true, Some((SpecPart::RouteFlag { parent: "iptables".into() }, 1)))]
    #[case::the_name_of_a_route("\"iptables", true, None)]
    #[case::a_flag_of_no_route("\"-", true, None)]
    #[rustfmt::skip]
    fn a_part_of_a_declaration(#[case] before: &str, #[case] in_route: bool, #[case] part: Option<(SpecPart, usize)>) {
        assert_eq!(spec_part(before.as_bytes(), in_route), part);
    }

    /// The words of a call are read as the program they are given to reads them: a quoted word
    /// by what is in the quotes, which is where the cursor is.
    #[rstest]
    #[case::single_quoted("'{}'", "{}", Quoting::Single, true)]
    #[case::double_quoted(r#""{}""#, "{}", Quoting::Double, true)]
    #[case::raw("r#'{}'#", "{}", Quoting::Single, true)]
    #[case::raw_of_two_hashes("r##'{}'##", "{}", Quoting::Single, true)]
    #[case::escaped(r#""\"{}\"""#, r#""{}""#, Quoting::Double, false)]
    fn a_quoted_word_is_read_by_what_is_quoted(
        #[case] word: &str,
        #[case] text: &str,
        #[case] quoting: Quoting,
        #[case] inside: bool,
    ) {
        let engine = test_engine();
        let mut ws = StateWorkingSet::new(&engine);
        let src = format!("extern find [...args: any]; find . -exec rm {word} ");
        let base = ws.next_span_start();
        let block = crate::parse(&mut ws, None, src.as_bytes(), false);
        let Expr::Call(call) = &block.pipelines[1].elements[0].expr.expr else {
            panic!("a call of `find`");
        };
        let (atoms, hole, typed) = native_atoms(&ws, call, base + src.len(), call.head.start);
        let word = &atoms[4];
        assert_eq!(
            (hole, typed, word.text, word.quoting),
            (5, 0, Some(text), quoting)
        );
        assert_eq!(word.inner.is_some(), inside);
    }

    /// Typed into a word with an escape, the cursor is as far into what is quoted as what is
    /// typed of it.
    #[test]
    fn the_cursor_in_an_escaped_word_is_in_what_it_says() {
        let engine = test_engine();
        let mut ws = StateWorkingSet::new(&engine);
        let src = r#"extern c [p: path]; c "a\"bc""#;
        let base = ws.next_span_start();
        let block = crate::parse(&mut ws, None, src.as_bytes(), false);
        let Expr::Call(call) = &block.pipelines[1].elements[0].expr.expr else {
            panic!("a call of `c`");
        };
        let quoted = src.find(r#""a\"bc""#).unwrap_or_default();
        let (atoms, hole, typed) = native_atoms(&ws, call, base + quoted + 5, call.head.start);
        assert_eq!((hole, typed, atoms[1].text), (1, 3, Some(r#"a"bc"#)));
    }

    /// The words after the cursor go on with the call until a pipe, a raw string read by what it
    /// says.
    #[test]
    fn the_words_after_the_cursor_end_at_the_pipe() {
        let words = trailing_atoms(" r#'{}'# -- end | next", 10);
        let read: Vec<_> = words.iter().map(|word| (word.text, word.quoting)).collect();
        let bare = Quoting::Bare;
        assert_eq!(
            read,
            [
                (Some("{}"), Quoting::Single),
                (Some("--"), bare),
                (Some("end"), bare)
            ]
        );
    }

    /// The site is on characters of the line, wherever the cursor is put, even past its end.
    #[test]
    fn the_site_is_on_characters_of_the_line() {
        #[rustfmt::skip]
        let lines = [
            "", " ", "🦀", "export ", "export d", "export extern ", "not ", "! ",
            r#"export extern "git ветка" [--флаг(-ф): string@источник.колонка(ключ: знач"#,
            r#"export type мой_тип = [(user: string "@")? host: string@хосты]"#,
            "overlay use 日本語", "use mod.nu [a, 🦀, ", "if $x.ветка == '🚀", "while not $ok ", "if ($a and ",
            "where ($a and ", "where размер > 10mb and ", "ls | where not type == ",
            "match $x.日本語 { '🦀' => $x.", "match $f.type { 'dir' => 1, _ if $f.type == ",
            "{|row: list<string>, 🦀: int| $row.", "{|{$a, ..$rest}| $rest.", "ls o> /tmp/🦀 ",
            "^cmd err> /tmp/x | ", r#"(git --opt="значение 🚀"#, r#"$"hello 🦀 (git checkout "#,
            r#"$"nested (if $a == '日本語' { ^cmd -f="#, "{ ключ: (git --flag=🦀 ",
            "extern cmd [arg: string@src.col(k: v, ", r###"type t = ["#{" expr "}"]"###,
            "^внешний --флаг='незакрытая 🦀", "r##'незакрытая '#", r#""экранированная \"🦀\" строка"#,
            "let x: record<a: int, 🦀: ", "@attr\nexport def foo [--bar(-б): string = {a: 1}] {",
        ];
        let engine = test_engine();
        for (index, line) in lines.iter().enumerate() {
            let mut ws = StateWorkingSet::new(&engine);
            // A file before it puts the line where its bytes are not where the file starts.
            let _ = ws.add_file(&format!("before_{index}.nu"), b"# before\n");
            let base = ws.next_span_start();
            let block = crate::parse(&mut ws, None, line.as_bytes(), false);
            let text = Span::new(base, base + line.len());
            let on_a_character = |at: usize| {
                (text.start..=text.end).contains(&at) && line.is_char_boundary(at - base)
            };
            for cursor in base..=text.end + 3 {
                let site = analyze(&ws, &block, text, cursor);
                let replaced = [site.at, site.replace.start, site.replace.end];
                assert!(
                    replaced.into_iter().all(on_a_character),
                    "`{line}` at {}: {site:?}",
                    cursor - base
                );
                assert!(site.replace.start <= site.replace.end);
            }
        }
    }

    /// The scan reads the text once: openers that nothing closes are not each followed to the
    /// end of the text.
    #[test]
    fn unmatched_placeholder_openers_are_scanned_once() {
        let text = "<".repeat(1_000_000);
        let started = nu_utils::time::Instant::now();
        assert!(placeholders(&text).next().is_none());
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    }
}
