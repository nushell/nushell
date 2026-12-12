//! Signature help shared by the REPL status line and `nu --lsp`: which call
//! a position sits in, and how that call's signature reads.

use nu_parser::cursor::pending_flag_value;
use nu_protocol::{
    PositionalArg, Signature, SyntaxShape,
    ast::{Argument, Block, Call, Expr, Expression, Traverse},
    engine::StateWorkingSet,
};
use std::{fmt, ops::ControlFlow};

/// The innermost internal call around a position.
pub struct ActiveCall<'a> {
    /// The call, as parsed.
    pub call: &'a Call,
    /// The position is on the command's name rather than its arguments.
    pub in_head: bool,
}

impl<'a> ActiveCall<'a> {
    /// How many positional arguments end before `pos`, which is the index of
    /// the positional parameter an argument at `pos` fills. One that takes
    /// more than it has is not over yet: a keyword awaiting its value, as
    /// `catch ` of a `try`, and a row condition at the end of the call, which
    /// goes on through `and`, `or` and whatever the cursor rests after.
    pub fn positionals_before(&self, pos: usize) -> usize {
        let arguments = &self.call.arguments;
        let open = |at: usize, arg: &Argument| match arg.expr().map(|expr| &expr.expr) {
            Some(Expr::Keyword(keyword)) => matches!(keyword.expr.expr, Expr::Garbage),
            Some(Expr::RowCondition(_)) => at + 1 == arguments.len(),
            _ => false,
        };
        // The first argument that is not over by `pos`: the ones before it are counted as the
        // call counts them.
        let current = arguments
            .iter()
            .enumerate()
            .position(|(at, arg)| {
                !matches!(arg, Argument::Named(..)) && (arg.span().end >= pos || open(at, arg))
            })
            .unwrap_or(arguments.len());
        self.call.positionals_before(current)
    }

    /// The positional argument an argument at `pos` fills, when the call has it.
    pub fn positional_at(&self, pos: usize) -> Option<&'a Expression> {
        self.call
            .positional_iter()
            .nth(self.positionals_before(pos))
    }

    /// Whether the token at `cursor` belongs to a flag: the cursor is on a
    /// flag or its value, or after a flag still awaiting its value, as in
    /// `into datetime --format `. After `ls --all ` it is not: the next token
    /// is a positional.
    pub fn in_flag(&self, working_set: &StateWorkingSet, cursor: usize) -> bool {
        let on_flag = self.call.arguments.iter().any(|arg| {
            let span = arg.span();
            matches!(arg, Argument::Named(..)) && span.start <= cursor && cursor <= span.end
        });
        let after_pending_flag = || {
            pending_flag_value(self.call, working_set, usize::MAX).is_some()
                && self
                    .call
                    .arguments
                    .last()
                    .is_some_and(|arg| arg.span().end <= cursor)
        };
        on_flag || after_pending_flag()
    }
}

/// The innermost internal call in `block` whose span contains `pos`.
///
/// A `pos` on a command's name finds that command when `on_name` is set.
/// Otherwise it finds the call that command is an argument of, the way
/// editors show `echo`'s signature with the cursor in `str` of
/// `echo (str length)`, and none at the top level.
pub fn find_active_call<'a>(
    block: &'a Block,
    working_set: &'a StateWorkingSet,
    pos: usize,
    on_name: bool,
) -> Option<ActiveCall<'a>> {
    block.find_map(working_set, &|expr| {
        find_active_call_in(expr, working_set, pos, on_name)
    })
}

/// [`find_active_call`] for one expression: `Continue` to look deeper,
/// `Break` with the call found, or with `None` when `expr` can't hold one.
fn find_active_call_in<'a>(
    expr: &'a Expression,
    working_set: &'a StateWorkingSet,
    pos: usize,
    on_name: bool,
) -> ControlFlow<Option<ActiveCall<'a>>> {
    if !expr.span.contains(pos) {
        return ControlFlow::Break(None);
    }
    let call = match &expr.expr {
        Expr::Call(call) => call,
        // The parameters of a closure being typed are no command.
        Expr::Closure(_) if in_closure_params(expr, working_set, pos) => {
            return ControlFlow::Break(None);
        }
        // An operator typed after a command goes on its last argument: the `=` that is on the
        // way to the `==` of `where name ==` is not the end of `where`.
        Expr::BinaryOp(lhs, ..) if matches!(lhs.expr, Expr::Call(_)) && lhs.span.end <= pos => {
            return find_active_call_in(lhs, working_set, lhs.span.end.saturating_sub(1), on_name);
        }
        _ => return ControlFlow::Continue(()),
    };
    if call.head.contains(pos) {
        return ControlFlow::Break(on_name.then_some(ActiveCall {
            call,
            in_head: true,
        }));
    }
    let closure = |e| find_active_call_in(e, working_set, pos, on_name);
    let inner = call
        .arguments
        .iter()
        .find_map(|arg| arg.expr().and_then(|e| e.find_map(working_set, &closure)));
    ControlFlow::Break(Some(inner.unwrap_or(ActiveCall {
        call,
        in_head: false,
    })))
}

/// Whether `pos` is in the parameters of the closure `expr`, the `|f, g|` of `{|f, g| ...}`. One
/// still being typed has no closing `|`, and the parser reads what is typed as a command.
pub fn in_closure_params(expr: &Expression, working_set: &StateWorkingSet, pos: usize) -> bool {
    if !matches!(expr.expr, Expr::Closure(_)) {
        return false;
    }
    let text = working_set.get_span_contents(expr.span);
    let Some(rest) = text.strip_prefix(b"{").map(<[u8]>::trim_ascii_start) else {
        return false;
    };
    if !rest.starts_with(b"|") {
        return false;
    }
    let start = text.len() - rest.len();
    let end = rest[1..]
        .iter()
        .position(|&byte| byte == b'|')
        .map_or(text.len(), |close| start + 2 + close);
    (expr.span.start + start..expr.span.start + end).contains(&pos)
}

/// A signature as signature help shows it, `str substring {flags} <range>
/// ...(rest)`, kept in parts so one parameter can be picked out.
pub struct SignatureLabel {
    /// The name, `{flags}` when the command has any, then one part per
    /// positional parameter: required, optional, rest.
    pub parts: Vec<String>,
    has_flags: bool,
    positionals: usize,
    has_rest: bool,
}

impl SignatureLabel {
    /// The label of `signature`, as signature help shows it.
    pub fn new(signature: &Signature) -> Self {
        let expand_keyword = |arg: &PositionalArg, optional: bool| match &arg.shape {
            SyntaxShape::Keyword(kwd, _) => {
                format!("{} <{}>", String::from_utf8_lossy(kwd), arg.name)
            }
            _ if optional => arg.name.clone(),
            _ => format!("<{}>", arg.name),
        };
        let has_flags = !signature.named.is_empty();
        let mut parts = vec![signature.name.clone()];
        if has_flags {
            parts.push("{flags}".into());
        }
        parts.extend(
            signature
                .required_positional
                .iter()
                .map(|arg| expand_keyword(arg, false)),
        );
        parts.extend(
            signature
                .optional_positional
                .iter()
                .map(|arg| format!("({})", expand_keyword(arg, true))),
        );
        if let Some(arg) = &signature.rest_positional {
            parts.push(format!("...({})", arg.name));
        }
        Self {
            parts,
            has_flags,
            positionals: signature.required_positional.len() + signature.optional_positional.len(),
            has_rest: signature.rest_positional.is_some(),
        }
    }

    /// The part of the `index`th positional parameter, the rest parameter
    /// past the others, or `None` when the command takes no more.
    pub fn positional_part(&self, index: usize) -> Option<usize> {
        let first = 1 + usize::from(self.has_flags);
        if index < self.positionals {
            Some(first + index)
        } else {
            self.has_rest.then_some(first + self.positionals)
        }
    }
}

impl fmt::Display for SignatureLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.parts.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax_highlight::LineParseCache;
    use nu_protocol::engine::EngineState;
    use std::sync::OnceLock;

    fn shell_engine() -> &'static EngineState {
        static ENGINE: OnceLock<EngineState> = OnceLock::new();
        ENGINE.get_or_init(|| {
            nu_command::add_shell_command_context(nu_cmd_lang::create_default_context())
        })
    }

    /// The name of the command that `find_active_call` finds around the last character of
    /// `before`, in `line`, and the index of the positional parameter an argument at the end of
    /// `before` fills.
    fn call_at(line: &str, before: &str, on_name: bool) -> Option<(String, usize)> {
        let engine_state = shell_engine();
        let parsed = LineParseCache::default().parsed(engine_state, line);
        let working_set = parsed.working_set(engine_state);
        let offset = parsed.global_span_offset;
        let search = offset + before.trim_end().len() - 1;
        let active = find_active_call(&parsed.block, &working_set, search, on_name)?;
        let name = working_set.get_decl(active.call.decl_id).name().to_owned();
        Some((name, active.positionals_before(offset + before.len())))
    }

    #[test]
    fn innermost_call_positional_indices_and_closure_parameters() {
        for (line, before, on_name, expected) in [
            ("ls | each {|f| $f.name }", "ls | ea", true, Some("each")),
            ("ls | each {|f| $f.name }", "ls | ea", false, None),
            (
                "ls | each {|f| $f.name }",
                "ls | each {|f",
                false,
                Some("each"),
            ),
            ("ls | each {|f", "ls | each {|f", false, Some("each")),
            (
                "ls | each {|f| $f.name | first 2 }",
                "ls | each {|f| $f.name | first 2",
                false,
                Some("first"),
            ),
            (
                "try { ls | first 2 } catch { 1 }",
                "try { ls | first 2",
                false,
                Some("first"),
            ),
            (
                "try { ls } catch { ls | first 2 }",
                "try { ls } catch { ls | first 2",
                false,
                Some("first"),
            ),
            (
                "try { ls } catch { 1 }",
                "try { ls } catch { 1",
                false,
                Some("try"),
            ),
            (
                "if (ls | first 2) > 3 { 1 }",
                "if (ls | first 2",
                false,
                Some("first"),
            ),
            (
                "if (ls | first 2) > 3 { 1 }",
                "if (ls | first 2) > 3",
                false,
                Some("if"),
            ),
            (
                "ls | where name =",
                "ls | where name =",
                false,
                Some("where"),
            ),
            ("ls | each {|f| $f.name }", "l", false, None),
        ] {
            let found = call_at(line, before, on_name).map(|(name, _)| name);
            assert_eq!(found.as_deref(), expected, "{line:?} after {before:?}");
        }

        for (line, expected) in [
            ("try { ls } ", 1),
            ("try { ls } catch ", 1),
            ("try { ls } catch { 1 } ", 2),
            ("try { ls } catch { 1 }", 1),
            ("ls | where size > 1kb ", 0),
            ("def f [a, b] {}; f 1 ", 1),
        ] {
            let (_, index) = call_at(line, line, false).expect("a call");
            assert_eq!(index, expected, "{line:?}");
        }

        let engine_state = shell_engine();
        #[rustfmt::skip]
        let closures = [
            ("{|f", 1, true), ("{|f, g", 5, true), ("{|f| $f}", 2, true), ("{|f| $f}", 3, true),
            ("{|f| $f}", 4, false), ("{ $f }", 2, false), ("{ |f| $f }", 2, true), ("{a: 1}", 1, false),
        ];
        for (closure, at, expected) in closures {
            let line = format!("do {closure}");
            let parsed = LineParseCache::default().parsed(engine_state, &line);
            let working_set = parsed.working_set(engine_state);
            let pos = parsed.global_span_offset + 3 + at;
            let found = parsed.block.find_map(&working_set, &|expr| {
                if matches!(expr.expr, Expr::Closure(_)) {
                    ControlFlow::Break(Some(in_closure_params(expr, &working_set, pos)))
                } else {
                    ControlFlow::Continue(())
                }
            });
            assert_eq!(found.unwrap_or(false), expected, "{closure:?} at {at}");
        }
    }
}
