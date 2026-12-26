//! Lite parsing converts a flat stream of tokens from the lexer to a syntax element structure that
//! can be parsed.

use crate::{Token, TokenContents};
use itertools::{Either, Itertools};
use nu_protocol::{ParseError, Span, ast::RedirectionSource, engine::StateWorkingSet};
use std::mem;

#[derive(Debug, Clone, Copy)]
pub enum LiteRedirectionTarget {
    File {
        connector: Span,
        file: Span,
        append: bool,
    },
    Pipe {
        connector: Span,
    },
    Incomplete {
        connector: Span,
    },
}

impl LiteRedirectionTarget {
    pub fn connector(&self) -> Span {
        match self {
            LiteRedirectionTarget::File { connector, .. }
            | LiteRedirectionTarget::Pipe { connector }
            | LiteRedirectionTarget::Incomplete { connector } => *connector,
        }
    }

    pub fn spans(&self) -> impl Iterator<Item = Span> {
        match *self {
            LiteRedirectionTarget::File {
                connector, file, ..
            } => Either::Left([connector, file].into_iter()),
            LiteRedirectionTarget::Pipe { connector }
            | LiteRedirectionTarget::Incomplete { connector } => {
                Either::Right(std::iter::once(connector))
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum LiteRedirection {
    Single {
        source: RedirectionSource,
        target: LiteRedirectionTarget,
    },
    Separate {
        out: LiteRedirectionTarget,
        err: LiteRedirectionTarget,
    },
}

impl LiteRedirection {
    pub fn spans(&self) -> impl Iterator<Item = Span> {
        match self {
            LiteRedirection::Single { target, .. } => Either::Left(target.spans()),
            LiteRedirection::Separate { out, err } => {
                Either::Right(out.spans().chain(err.spans()).sorted())
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LiteCommand {
    pub pipe: Option<Span>,
    pub comments: Vec<Span>,
    pub parts: Vec<Span>,
    pub redirection: Option<LiteRedirection>,
    /// one past the end indices of attributes
    pub attribute_idx: Vec<usize>,
}

impl LiteCommand {
    fn push(&mut self, span: Span) {
        self.parts.push(span);
    }

    fn check_accepts_redirection(&self, span: Span) -> Option<ParseError> {
        self.parts
            .is_empty()
            .then_some(ParseError::UnexpectedRedirection { span })
    }

    fn try_add_redirection(
        &mut self,
        source: RedirectionSource,
        target: LiteRedirectionTarget,
    ) -> Result<(), ParseError> {
        let redirection = match (self.redirection.clone(), source) {
            (None, _) if self.parts.is_empty() => Err(ParseError::UnexpectedRedirection {
                span: target.connector(),
            }),
            (None, source) => Ok(LiteRedirection::Single { source, target }),
            (
                Some(LiteRedirection::Single {
                    source: RedirectionSource::Stdout,
                    target: out,
                }),
                RedirectionSource::Stderr,
            ) => Ok(LiteRedirection::Separate { out, err: target }),
            (
                Some(LiteRedirection::Single {
                    source: RedirectionSource::Stderr,
                    target: err,
                }),
                RedirectionSource::Stdout,
            ) => Ok(LiteRedirection::Separate { out: target, err }),
            (
                Some(LiteRedirection::Single {
                    source,
                    target: first,
                }),
                _,
            ) => Err(ParseError::MultipleRedirections(
                source,
                first.connector(),
                target.connector(),
            )),
            (
                Some(LiteRedirection::Separate { out, .. }),
                RedirectionSource::Stdout | RedirectionSource::StdoutAndStderr,
            ) => Err(ParseError::MultipleRedirections(
                RedirectionSource::Stdout,
                out.connector(),
                target.connector(),
            )),
            (Some(LiteRedirection::Separate { err, .. }), RedirectionSource::Stderr) => {
                Err(ParseError::MultipleRedirections(
                    RedirectionSource::Stderr,
                    err.connector(),
                    target.connector(),
                ))
            }
        }?;

        self.redirection = Some(redirection);

        Ok(())
    }

    /// Records a redirection operator that has no target, so it stays a
    /// redirection instead of becoming a command argument. If the command
    /// can't take the redirection, the operator is kept as a plain part.
    fn add_incomplete_redirection(&mut self, source: RedirectionSource, connector: Span) {
        let target = LiteRedirectionTarget::Incomplete { connector };
        if self.try_add_redirection(source, target).is_err() {
            self.push(connector);
        }
    }

    pub fn parts_including_redirection(&self) -> impl Iterator<Item = Span> + '_ {
        self.parts
            .iter()
            .copied()
            .chain(
                self.redirection
                    .iter()
                    .flat_map(|redirection| redirection.spans()),
            )
            .sorted_unstable_by_key(|a| (a.start, a.end))
    }

    pub fn command_parts(&self) -> &[Span] {
        let command_start = self.attribute_idx.last().copied().unwrap_or(0);
        &self.parts[command_start..]
    }

    pub fn has_attributes(&self) -> bool {
        !self.attribute_idx.is_empty()
    }

    pub fn attribute_commands(&'_ self) -> impl Iterator<Item = LiteCommand> + '_ {
        std::iter::once(0)
            .chain(self.attribute_idx.iter().copied())
            .tuple_windows()
            .map(|(s, e)| LiteCommand {
                parts: self.parts[s..e].to_owned(),
                ..Default::default()
            })
    }
}

#[derive(Debug, Clone, Default)]
pub struct LitePipeline {
    pub commands: Vec<LiteCommand>,
}

impl LitePipeline {
    fn push(&mut self, element: &mut LiteCommand) {
        if !element.parts.is_empty() || element.redirection.is_some() {
            self.commands.push(mem::take(element));
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LiteBlock {
    pub block: Vec<LitePipeline>,
}

impl LiteBlock {
    fn push(&mut self, pipeline: &mut LitePipeline) {
        if !pipeline.commands.is_empty() {
            self.block.push(mem::take(pipeline));
        }
    }
}

fn last_non_comment_token(tokens: &[Token], cur_idx: usize) -> Option<TokenContents> {
    let mut expect = TokenContents::Comment;
    for token in tokens.iter().take(cur_idx).rev() {
        // skip ([Comment]+ [Eol]) pair
        match (token.contents, expect) {
            (TokenContents::Comment, TokenContents::Comment)
            | (TokenContents::Comment, TokenContents::Eol) => expect = TokenContents::Eol,
            (TokenContents::Eol, TokenContents::Eol) => expect = TokenContents::Comment,
            (token, _) => return Some(token),
        }
    }
    None
}

#[derive(PartialEq, Eq)]
enum Mode {
    Assignment,
    Attribute,
    Normal,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypeAnnotationKind {
    /// `[export] type <name> = <type>` (type follows `=`, in `Mode::Assignment`).
    TypeAlias,
    /// `let`, `mut`, or `[export] const` `<var>: <type> [= <expr>]` (type precedes `=`).
    Binding,
    /// `for <var>: <type> in <iter> { ... }` (type precedes `in`).
    ForVar,
    /// `[export] def` or `[export] extern` `[flags] <name> <params>: <io_types> [{ ... }]`.
    CommandSignature,
}

/// Update the nesting depth of `<...>` in a type annotation token.
///
/// Ignores `<` and `>` inside quoted strings (`"..."`, `'...'`, `` `...` ``,
/// `r#'...'#`), `#` comments, and bracketed groups (`(...)`, `[...]`, `{...}`),
/// which are already kept together as single tokens by the lexer.
pub(crate) fn update_type_angle_depth(bytes: &[u8], depth: &mut usize) {
    let mut i = 0;
    let mut bracket_depth: usize = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => {
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
            }
            b'\'' | b'`' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'r' if i + 1 < bytes.len()
                && bytes[i + 1] == b'#'
                && (i == 0
                    || matches!(
                        bytes[i - 1],
                        b'<' | b',' | b':' | b' ' | b'\t' | b'\n' | b'\r'
                    )) =>
            {
                let mut hashes = 0;
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'\'' {
                    i = j + 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\''
                            && i + hashes < bytes.len()
                            && bytes[i + 1..i + 1 + hashes].iter().all(|&b| b == b'#')
                        {
                            i += 1 + hashes;
                            break;
                        }
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            b'(' | b'[' | b'{' => {
                bracket_depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
            }
            b'<' if bracket_depth == 0 => {
                *depth += 1;
                i += 1;
            }
            b'>' if bracket_depth == 0 => {
                *depth = depth.saturating_sub(1);
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
}

/// Whether the next token of `command` is in a type annotation position where `<...>` can span
/// multiple lines.
fn type_annotation_kind(
    working_set: &StateWorkingSet,
    command: &LiteCommand,
    mode: &Mode,
) -> Option<TypeAnnotationKind> {
    let parts = command.command_parts();
    let (head, rest) = match parts.first().map(|&s| working_set.get_span_contents(s)) {
        Some(b"export") => match parts.get(1).map(|&s| working_set.get_span_contents(s)) {
            Some(kw @ (b"type" | b"const" | b"def" | b"extern")) => (kw, &parts[2..]),
            _ => return None,
        },
        Some(kw @ (b"type" | b"let" | b"mut" | b"const" | b"for" | b"def" | b"extern")) => {
            (kw, &parts[1..])
        }
        _ => return None,
    };

    match head {
        b"type" => (*mode == Mode::Assignment).then_some(TypeAnnotationKind::TypeAlias),
        b"let" | b"mut" | b"const" => (*mode == Mode::Normal
            && rest
                .first()
                .is_some_and(|&s| working_set.get_span_contents(s).ends_with(b":")))
        .then_some(TypeAnnotationKind::Binding),
        b"for" => (*mode == Mode::Normal
            && rest
                .first()
                .is_some_and(|&s| working_set.get_span_contents(s).ends_with(b":"))
            && !rest[1..]
                .iter()
                .any(|&s| working_set.get_span_contents(s) == b"in"))
        .then_some(TypeAnnotationKind::ForVar),
        b"def" | b"extern" => {
            if *mode != Mode::Normal {
                return None;
            }
            // Skip switches and command name (`def [--env] <name> [--wrapped] <params>[:] ...`).
            let mut idx = 0;
            while idx < rest.len() && working_set.get_span_contents(rest[idx]).starts_with(b"-") {
                idx += 1;
            }
            // Command name.
            if idx >= rest.len() {
                return None;
            }
            idx += 1;
            while idx < rest.len() && working_set.get_span_contents(rest[idx]).starts_with(b"-") {
                idx += 1;
            }
            let sig_bytes = working_set.get_span_contents(*rest.get(idx)?);
            if !sig_bytes.starts_with(b"[") && !sig_bytes.starts_with(b"(") {
                return None;
            }
            let after_colon = if sig_bytes.ends_with(b":") {
                &rest[idx + 1..]
            } else if rest
                .get(idx + 1)
                .is_some_and(|&s| working_set.get_span_contents(s) == b":")
            {
                &rest[idx + 2..]
            } else {
                return None;
            };
            let body_started = after_colon
                .iter()
                .any(|&s| working_set.get_span_contents(s).starts_with(b"{"));
            (!body_started).then_some(TypeAnnotationKind::CommandSignature)
        }
        _ => None,
    }
}

pub fn lite_parse(
    tokens: &[Token],
    working_set: &StateWorkingSet,
) -> (LiteBlock, Option<ParseError>) {
    if tokens.is_empty() {
        return (LiteBlock::default(), None);
    }

    let mut block = LiteBlock::default();
    let mut pipeline = LitePipeline::default();
    let mut command = LiteCommand::default();

    let mut last_token = TokenContents::Eol;
    let mut file_redirection = None;
    let mut curr_comment: Option<Vec<Span>> = None;
    let mut mode = Mode::Normal;
    let mut type_angle_depth: usize = 0;
    let mut error = None;
    let mut empty_pipe_error = None;

    for (idx, token) in tokens.iter().enumerate() {
        match mode {
            Mode::Attribute => {
                match &token.contents {
                    // Consume until semicolon or terminating EOL. Attributes can't contain pipelines or redirections.
                    TokenContents::Eol | TokenContents::Semicolon => {
                        command.attribute_idx.push(command.parts.len());
                        mode = Mode::Normal;
                        if let TokenContents::Eol | TokenContents::Semicolon = last_token {
                            // Clear out the comment as we're entering a new comment
                            curr_comment = None;
                            pipeline.push(&mut command);
                            block.push(&mut pipeline);
                        }
                    }
                    TokenContents::Comment => {
                        command.comments.push(token.span);
                        curr_comment = None;
                    }
                    _ => command.push(token.span),
                }
            }
            Mode::Assignment => {
                match &token.contents {
                    // Consume until semicolon or terminating EOL. Assignments absorb pipelines and
                    // redirections.
                    TokenContents::Eol => {
                        if type_angle_depth == 0 {
                            // Handle `[Command] [Pipe] ([Comment] | [Eol])+ [Command]`
                            //
                            // `[Eol]` branch checks if previous token is `[Pipe]` to construct pipeline
                            // and so `[Comment] | [Eol]` should be ignore to make it work
                            let actual_token = last_non_comment_token(tokens, idx);
                            if actual_token != Some(TokenContents::Pipe) {
                                mode = Mode::Normal;
                                pipeline.push(&mut command);
                                block.push(&mut pipeline);
                            }

                            if last_token == TokenContents::Eol {
                                // Clear out the comment as we're entering a new comment
                                curr_comment = None;
                            }
                        }
                    }
                    TokenContents::Semicolon => {
                        mode = Mode::Normal;
                        type_angle_depth = 0;
                        pipeline.push(&mut command);
                        block.push(&mut pipeline);
                    }
                    TokenContents::Comment => {
                        // Comments inside a multiline type annotation stay in the source range for
                        // `lex_signature` to skip without polluting command comments.
                        if type_angle_depth == 0 {
                            command.comments.push(token.span);
                            curr_comment = None;
                        }
                    }
                    _ => {
                        if type_angle_depth > 0
                            || type_annotation_kind(working_set, &command, &mode).is_some()
                        {
                            update_type_angle_depth(
                                working_set.get_span_contents(token.span),
                                &mut type_angle_depth,
                            );
                        }
                        command.push(token.span);
                    }
                }
            }
            Mode::Normal => {
                if type_angle_depth > 0 {
                    match &token.contents {
                        TokenContents::Eol | TokenContents::Comment => {}
                        TokenContents::Semicolon => {
                            type_angle_depth = 0;
                            pipeline.push(&mut command);
                            block.push(&mut pipeline);
                        }
                        TokenContents::AssignmentOperator
                            if type_annotation_kind(working_set, &command, &mode)
                                == Some(TypeAnnotationKind::Binding) =>
                        {
                            // Unclosed `<` before `=` in `let`/`mut`/`const`: leave the type
                            // annotation so `=` still starts the value and the rest of the file
                            // isn't swallowed.
                            type_angle_depth = 0;
                            mode = Mode::Assignment;
                            command.push(token.span);
                        }
                        TokenContents::Pipe
                        | TokenContents::PipePipe
                        | TokenContents::ErrGreaterPipe
                        | TokenContents::OutErrGreaterPipe => {
                            // Unclosed `<` before a pipe: stop absorbing lines and hand the pipe
                            // to normal pipeline handling.
                            type_angle_depth = 0;
                            if matches!(token.contents, TokenContents::PipePipe) {
                                error = error.or(Some(ParseError::ShellOrOr(token.span)));
                                command.push(token.span);
                            } else {
                                if matches!(token.contents, TokenContents::ErrGreaterPipe) {
                                    let target = LiteRedirectionTarget::Pipe {
                                        connector: token.span,
                                    };
                                    if let Err(err) = command
                                        .try_add_redirection(RedirectionSource::Stderr, target)
                                    {
                                        error = error.or(Some(err));
                                    }
                                } else if matches!(token.contents, TokenContents::OutErrGreaterPipe)
                                {
                                    let target = LiteRedirectionTarget::Pipe {
                                        connector: token.span,
                                    };
                                    if let Err(err) = command.try_add_redirection(
                                        RedirectionSource::StdoutAndStderr,
                                        target,
                                    ) {
                                        error = error.or(Some(err));
                                    }
                                }
                                command.pipe = Some(token.span);
                                pipeline.push(&mut command);
                            }
                        }
                        _ => {
                            let bytes = working_set.get_span_contents(token.span);
                            if bytes.starts_with(b"{")
                                && type_annotation_kind(working_set, &command, &mode)
                                    == Some(TypeAnnotationKind::CommandSignature)
                            {
                                // Unclosed `<` before `def` body `{ ... }`: close type tracking
                                // so the command still ends after the body.
                                type_angle_depth = 0;
                            } else {
                                update_type_angle_depth(bytes, &mut type_angle_depth);
                            }
                            command.push(token.span);
                        }
                    }
                } else if let Some((source, append, span)) = file_redirection.take() {
                    match &token.contents {
                        TokenContents::PipePipe => {
                            error = error.or(Some(ParseError::ShellOrOr(token.span)));
                            command.push(span);
                            command.push(token.span);
                        }
                        TokenContents::Item => {
                            let target = LiteRedirectionTarget::File {
                                connector: span,
                                file: token.span,
                                append,
                            };
                            if let Err(err) = command.try_add_redirection(source, target) {
                                error = error.or(Some(err));
                                command.push(span);
                                command.push(token.span)
                            }
                        }
                        TokenContents::AssignmentOperator => {
                            error = error
                                .or(Some(ParseError::Expected("redirection target", token.span)));
                            command.push(span);
                            command.push(token.span);
                        }
                        TokenContents::OutGreaterThan
                        | TokenContents::OutGreaterGreaterThan
                        | TokenContents::ErrGreaterThan
                        | TokenContents::ErrGreaterGreaterThan
                        | TokenContents::OutErrGreaterThan
                        | TokenContents::OutErrGreaterGreaterThan => {
                            error = error
                                .or(Some(ParseError::Expected("redirection target", token.span)));
                            command.push(span);
                            command.push(token.span);
                        }
                        TokenContents::Pipe
                        | TokenContents::ErrGreaterPipe
                        | TokenContents::OutErrGreaterPipe => {
                            error = error
                                .or(Some(ParseError::Expected("redirection target", token.span)));
                            command.add_incomplete_redirection(source, span);
                            command.pipe = Some(token.span);
                            pipeline.push(&mut command);
                        }
                        TokenContents::Eol => {
                            error = error
                                .or(Some(ParseError::Expected("redirection target", token.span)));
                            command.add_incomplete_redirection(source, span);
                            pipeline.push(&mut command);
                        }
                        TokenContents::Semicolon => {
                            error = error
                                .or(Some(ParseError::Expected("redirection target", token.span)));
                            command.add_incomplete_redirection(source, span);
                            pipeline.push(&mut command);
                            block.push(&mut pipeline);
                        }
                        TokenContents::Comment => {
                            error =
                                error.or(Some(ParseError::Expected("redirection target", span)));
                            command.add_incomplete_redirection(source, span);
                            command.comments.push(token.span);
                            curr_comment = None;
                        }
                    }
                } else {
                    match &token.contents {
                        TokenContents::PipePipe => {
                            error = error.or(Some(ParseError::ShellOrOr(token.span)));
                            command.push(token.span);
                        }
                        TokenContents::Item => {
                            // FIXME: This is commented out to preserve old parser behavior,
                            // but we should probably error here.
                            //
                            // if element.redirection.is_some() {
                            //     error = error.or(Some(ParseError::LabeledError(
                            //         "Unexpected positional".into(),
                            //         "cannot add positional arguments after output redirection".into(),
                            //         token.span,
                            //     )));
                            // }
                            //
                            // For example, this is currently allowed: ^echo thing o> out.txt extra_arg

                            let bytes = working_set.get_span_contents(token.span);
                            if bytes.starts_with(b"@") {
                                if let TokenContents::Eol | TokenContents::Semicolon = last_token {
                                    mode = Mode::Attribute;
                                }
                                command.push(token.span);
                            } else {
                                // If we have a comment, go ahead and attach it
                                if let Some(curr_comment) = curr_comment.take() {
                                    command.comments = curr_comment;
                                }
                                if !bytes.starts_with(b"{")
                                    && type_annotation_kind(working_set, &command, &mode).is_some()
                                {
                                    update_type_angle_depth(bytes, &mut type_angle_depth);
                                }
                                command.push(token.span);
                            }
                        }
                        TokenContents::AssignmentOperator => {
                            // When in assignment mode, we'll just consume pipes or redirections as part of
                            // the command.
                            mode = Mode::Assignment;
                            if let Some(curr_comment) = curr_comment.take() {
                                command.comments = curr_comment;
                            }
                            command.push(token.span);
                        }
                        TokenContents::OutGreaterThan => {
                            error = error.or(command.check_accepts_redirection(token.span));
                            file_redirection = Some((RedirectionSource::Stdout, false, token.span));
                        }
                        TokenContents::OutGreaterGreaterThan => {
                            error = error.or(command.check_accepts_redirection(token.span));
                            file_redirection = Some((RedirectionSource::Stdout, true, token.span));
                        }
                        TokenContents::ErrGreaterThan => {
                            error = error.or(command.check_accepts_redirection(token.span));
                            file_redirection = Some((RedirectionSource::Stderr, false, token.span));
                        }
                        TokenContents::ErrGreaterGreaterThan => {
                            error = error.or(command.check_accepts_redirection(token.span));
                            file_redirection = Some((RedirectionSource::Stderr, true, token.span));
                        }
                        TokenContents::OutErrGreaterThan => {
                            error = error.or(command.check_accepts_redirection(token.span));
                            file_redirection =
                                Some((RedirectionSource::StdoutAndStderr, false, token.span));
                        }
                        TokenContents::OutErrGreaterGreaterThan => {
                            error = error.or(command.check_accepts_redirection(token.span));
                            file_redirection =
                                Some((RedirectionSource::StdoutAndStderr, true, token.span));
                        }
                        TokenContents::ErrGreaterPipe => {
                            let target = LiteRedirectionTarget::Pipe {
                                connector: token.span,
                            };
                            if let Err(err) =
                                command.try_add_redirection(RedirectionSource::Stderr, target)
                            {
                                error = error.or(Some(err));
                            }
                            command.pipe = Some(token.span);
                            pipeline.push(&mut command);
                        }
                        TokenContents::OutErrGreaterPipe => {
                            let target = LiteRedirectionTarget::Pipe {
                                connector: token.span,
                            };
                            if let Err(err) = command
                                .try_add_redirection(RedirectionSource::StdoutAndStderr, target)
                            {
                                error = error.or(Some(err));
                            }
                            command.pipe = Some(token.span);
                            pipeline.push(&mut command);
                        }
                        TokenContents::Pipe => {
                            if command.parts.is_empty() && command.redirection.is_none() {
                                empty_pipe_error = empty_pipe_error
                                    .or(Some(ParseError::Expected("command", token.span)));
                            }
                            command.pipe = Some(token.span);
                            pipeline.push(&mut command);
                        }
                        TokenContents::Eol => {
                            // Handle `[Command] [Pipe] ([Comment] | [Eol])+ [Command]`
                            //
                            // `[Eol]` branch checks if previous token is `[Pipe]` to construct pipeline
                            // and so `[Comment] | [Eol]` should be ignore to make it work
                            let actual_token = last_non_comment_token(tokens, idx);
                            if actual_token != Some(TokenContents::Pipe) {
                                pipeline.push(&mut command);
                                block.push(&mut pipeline);
                            }

                            if last_token == TokenContents::Eol {
                                // Clear out the comment as we're entering a new comment
                                curr_comment = None;
                            }
                        }
                        TokenContents::Semicolon => {
                            pipeline.push(&mut command);
                            block.push(&mut pipeline);
                        }
                        TokenContents::Comment => {
                            // Comment is beside something
                            if last_token != TokenContents::Eol {
                                command.comments.push(token.span);
                                curr_comment = None;
                            } else {
                                // Comment precedes something
                                if let Some(curr_comment) = &mut curr_comment {
                                    curr_comment.push(token.span);
                                } else {
                                    curr_comment = Some(vec![token.span]);
                                }
                            }
                        }
                    }
                }
            }
        }

        last_token = token.contents;
    }

    if let Some((source, _, span)) = file_redirection {
        error = error.or(Some(ParseError::Expected("redirection target", span)));
        command.add_incomplete_redirection(source, span);
    }

    if let Mode::Attribute = mode {
        command.attribute_idx.push(command.parts.len());
    }

    pipeline.push(&mut command);
    block.push(&mut pipeline);

    // Newlines after the last `|` don't end the pipeline either.
    let end = tokens
        .iter()
        .rposition(|token| token.contents != TokenContents::Eol)
        .map_or(0, |idx| idx + 1);
    let error = error.or(empty_pipe_error).or_else(|| {
        (last_non_comment_token(tokens, end) == Some(TokenContents::Pipe)).then(|| {
            ParseError::UnexpectedEof("pipeline missing end".into(), tokens[tokens.len() - 1].span)
        })
    });
    (block, error)
}
