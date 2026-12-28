use super::{DataSlice, Instruction, IrBlock, Literal, ParserInfo, RedirectMode};
use crate::{
    DeclId, VarId,
    ast::{ImportPatternMember, Pattern},
    engine::EngineState,
};
use std::fmt::{self};

pub struct FmtIrBlock<'a> {
    pub(super) engine_state: &'a EngineState,
    pub(super) ir_block: &'a IrBlock,
}

impl fmt::Display for FmtIrBlock<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plural = |count| if count == 1 { "" } else { "s" };
        writeln!(
            f,
            "# {} register{}, {} instruction{}, {} byte{} of data",
            self.ir_block.register_count,
            plural(self.ir_block.register_count as usize),
            self.ir_block.instructions.len(),
            plural(self.ir_block.instructions.len()),
            self.ir_block.data.len(),
            plural(self.ir_block.data.len()),
        )?;
        if self.ir_block.file_count > 0 {
            writeln!(
                f,
                "# {} file{} used for redirection",
                self.ir_block.file_count,
                plural(self.ir_block.file_count as usize)
            )?;
        }
        for (index, instruction) in self.ir_block.instructions.iter().enumerate() {
            let formatted = format!(
                "{:-4}: {}",
                index,
                FmtInstruction {
                    engine_state: self.engine_state,
                    instruction,
                    data: &self.ir_block.data,
                }
            );
            let comment = &self.ir_block.comments[index];
            if comment.is_empty() {
                writeln!(f, "{formatted}")?;
            } else {
                writeln!(f, "{formatted:40} # {comment}")?;
            }
        }
        Ok(())
    }
}

pub struct FmtInstruction<'a> {
    pub(super) engine_state: &'a EngineState,
    pub(super) instruction: &'a Instruction,
    pub(super) data: &'a [u8],
}

impl fmt::Display for FmtInstruction<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const WIDTH: usize = 22;

        match self.instruction {
            Instruction::Unreachable => {
                write!(f, "{:WIDTH$}", "unreachable")
            }
            Instruction::LoadLiteral { dst, lit } => {
                let lit = FmtLiteral {
                    literal: lit,
                    data: self.data,
                };
                write!(f, "{:WIDTH$} {dst}, {lit}", "load-literal")
            }
            Instruction::LoadValue { dst, val } => {
                let val = val.to_debug_string();
                write!(f, "{:WIDTH$} {dst}, {val}", "load-value")
            }
            Instruction::Move { dst, src } => {
                write!(f, "{:WIDTH$} {dst}, {src}", "move")
            }
            Instruction::Clone { dst, src } => {
                write!(f, "{:WIDTH$} {dst}, {src}", "clone")
            }
            Instruction::Collect { src_dst } => {
                write!(f, "{:WIDTH$} {src_dst}", "collect")
            }
            Instruction::CheckedCollect { src_dst } => {
                write!(f, "{:WIDTH$} {src_dst}", "checked-collect")
            }
            Instruction::TryCollect { src_dst } => {
                write!(f, "{:WIDTH$} {src_dst}", "try-collect")
            }
            Instruction::Span { src_dst } => {
                write!(f, "{:WIDTH$} {src_dst}", "span")
            }
            Instruction::Drop { src } => {
                write!(f, "{:WIDTH$} {src}", "drop")
            }
            Instruction::Drain { src } => {
                write!(f, "{:WIDTH$} {src}", "drain")
            }
            Instruction::DrainIfEnd { src } => {
                write!(f, "{:WIDTH$} {src}", "drain-if-end")
            }
            Instruction::LoadVariable {
                dst,
                var_id,
                preserve_origin,
            } => {
                let var = FmtVar::new(self.engine_state, *var_id);
                if *preserve_origin {
                    write!(f, "{:WIDTH$} {dst}, {var}", "load-variable-origin")
                } else {
                    write!(f, "{:WIDTH$} {dst}, {var}", "load-variable")
                }
            }
            Instruction::TakeVariable { dst, var_id } => {
                let var = FmtVar::new(self.engine_state, *var_id);
                write!(f, "{:WIDTH$} {dst}, {var}", "take-variable")
            }
            Instruction::StoreVariable { var_id, src } => {
                let var = FmtVar::new(self.engine_state, *var_id);
                write!(f, "{:WIDTH$} {var}, {src}", "store-variable")
            }
            Instruction::DropVariable { var_id } => {
                let var = FmtVar::new(self.engine_state, *var_id);
                write!(f, "{:WIDTH$} {var}", "drop-variable")
            }
            Instruction::LoadEnv { dst, key } => {
                let key = FmtData(self.data, *key);
                write!(f, "{:WIDTH$} {dst}, {key}", "load-env")
            }
            Instruction::LoadEnvOpt { dst, key } => {
                let key = FmtData(self.data, *key);
                write!(f, "{:WIDTH$} {dst}, {key}", "load-env-opt")
            }
            Instruction::StoreEnv { key, src } => {
                let key = FmtData(self.data, *key);
                write!(f, "{:WIDTH$} {key}, {src}", "store-env")
            }
            Instruction::PushPositional { src } => {
                write!(f, "{:WIDTH$} {src}", "push-positional")
            }
            Instruction::AppendRest { src } => {
                write!(f, "{:WIDTH$} {src}", "append-rest")
            }
            Instruction::PushFlag { name } => {
                let name = FmtData(self.data, *name);
                write!(f, "{:WIDTH$} {name}", "push-flag")
            }
            Instruction::PushShortFlag { short } => {
                let short = FmtData(self.data, *short);
                write!(f, "{:WIDTH$} {short}", "push-short-flag")
            }
            Instruction::PushNamed {
                name,
                src,
                attached,
            } => {
                let name = FmtData(self.data, *name);
                let attached = if *attached { ", attached" } else { "" };
                write!(f, "{:WIDTH$} {name}, {src}{attached}", "push-named")
            }
            Instruction::PushShortNamed { short, src } => {
                let short = FmtData(self.data, *short);
                write!(f, "{:WIDTH$} {short}, {src}", "push-short-named")
            }
            Instruction::PushParserInfo { name, info } => {
                let name = FmtData(self.data, *name);
                let info = FmtParserInfo(self.engine_state, info);
                write!(f, "{:WIDTH$} {name}, {info}", "push-parser-info")
            }
            Instruction::RedirectOut { mode } => {
                write!(f, "{:WIDTH$} {mode}", "redirect-out")
            }
            Instruction::RedirectErr { mode } => {
                write!(f, "{:WIDTH$} {mode}", "redirect-err")
            }
            Instruction::CheckErrRedirected { src } => {
                write!(f, "{:WIDTH$} {src}", "check-err-redirected")
            }
            Instruction::OpenFile {
                file_num,
                path,
                append,
            } => {
                write!(
                    f,
                    "{:WIDTH$} file({file_num}), {path}, append = {append:?}",
                    "open-file"
                )
            }
            Instruction::WriteFile { file_num, src } => {
                write!(f, "{:WIDTH$} file({file_num}), {src}", "write-file")
            }
            Instruction::CloseFile { file_num } => {
                write!(f, "{:WIDTH$} file({file_num})", "close-file")
            }
            Instruction::Call { decl_id, src_dst } => {
                let decl = FmtDecl::new(self.engine_state, *decl_id);
                write!(f, "{:WIDTH$} {decl}, {src_dst}", "call")
            }
            Instruction::StringAppend { src_dst, val } => {
                write!(f, "{:WIDTH$} {src_dst}, {val}", "string-append")
            }
            Instruction::GlobFrom { src_dst, no_expand } => {
                let no_expand = if *no_expand { "no-expand" } else { "expand" };
                write!(f, "{:WIDTH$} {src_dst}, {no_expand}", "glob-from",)
            }
            Instruction::ListPush { src_dst, item } => {
                write!(f, "{:WIDTH$} {src_dst}, {item}", "list-push")
            }
            Instruction::ListSpread { src_dst, items } => {
                write!(f, "{:WIDTH$} {src_dst}, {items}", "list-spread")
            }
            Instruction::RecordInsert { src_dst, key, val } => {
                write!(f, "{:WIDTH$} {src_dst}, {key}, {val}", "record-insert")
            }
            Instruction::RecordSpread { src_dst, items } => {
                write!(f, "{:WIDTH$} {src_dst}, {items}", "record-spread")
            }
            Instruction::Not { src_dst } => {
                write!(f, "{:WIDTH$} {src_dst}", "not")
            }
            Instruction::BinaryOp { lhs_dst, op, rhs } => {
                write!(f, "{:WIDTH$} {lhs_dst}, {op:?}, {rhs}", "binary-op")
            }
            Instruction::FollowCellPath { src_dst, path } => {
                write!(f, "{:WIDTH$} {src_dst}, {path}", "follow-cell-path")
            }
            Instruction::CloneCellPath { dst, src, path } => {
                write!(f, "{:WIDTH$} {dst}, {src}, {path}", "clone-cell-path")
            }
            Instruction::UpsertCellPath {
                src_dst,
                path,
                new_value,
            } => {
                write!(
                    f,
                    "{:WIDTH$} {src_dst}, {path}, {new_value}",
                    "upsert-cell-path"
                )
            }
            Instruction::UpdateVarCellPath {
                var_id,
                cell_path,
                new_value,
            } => {
                let var = FmtVar::new(self.engine_state, *var_id);
                write!(
                    f,
                    "{:WIDTH$} {var}, {cell_path}, {new_value}",
                    "update-var-cell-path"
                )
            }
            Instruction::UpdateVarBinaryOp { update, rhs } => {
                let var = FmtVar::new(self.engine_state, update.var_id);
                let op = update.op.item;
                write!(f, "{:WIDTH$} {var}", "update-var-binary-op")?;
                for member in &update.path {
                    write!(f, ".{member}")?;
                }
                write!(f, ", {op:?}, {rhs}")
            }
            Instruction::Jump { index } => {
                write!(f, "{:WIDTH$} {index}", "jump")
            }
            Instruction::UnwindJump { index, handlers } => {
                write!(f, "{:WIDTH$} {index}, handlers {handlers}", "unwind-jump")
            }
            Instruction::BranchIf { cond, index } => {
                write!(f, "{:WIDTH$} {cond}, {index}", "branch-if")
            }
            Instruction::BranchIfEmpty { src, index } => {
                write!(f, "{:WIDTH$} {src}, {index}", "branch-if-empty")
            }
            Instruction::Match {
                pattern,
                src,
                index,
            } => {
                let pattern = FmtPattern {
                    engine_state: self.engine_state,
                    pattern,
                };
                write!(f, "{:WIDTH$} ({pattern}), {src}, {index}", "match")
            }
            Instruction::Destructure { pattern, src } => {
                let pattern = FmtPattern {
                    engine_state: self.engine_state,
                    pattern,
                };
                write!(f, "{:WIDTH$} ({pattern}), {src}", "destructure")
            }
            Instruction::CheckMatchGuard { src } => {
                write!(f, "{:WIDTH$} {src}", "check-match-guard")
            }
            Instruction::Iterate {
                dst,
                stream,
                end_index,
            } => {
                write!(f, "{:WIDTH$} {dst}, {stream}, end {end_index}", "iterate")
            }
            Instruction::OnError { index } => {
                write!(f, "{:WIDTH$} {index}", "on-error")
            }
            Instruction::FinallyInto { index, dst } => {
                write!(f, "{:WIDTH$} {index}, {dst}", "finally-into")
            }
            Instruction::OnErrorInto { index, dst } => {
                write!(f, "{:WIDTH$} {index}, {dst}", "on-error-into")
            }
            Instruction::PopErrorHandler => {
                write!(f, "{:WIDTH$}", "pop-error-handler")
            }
            Instruction::BeginFinally => {
                write!(f, "{:WIDTH$}", "begin-finally")
            }
            Instruction::EndFinally => {
                write!(f, "{:WIDTH$}", "end-finally")
            }
            Instruction::ReturnEarly { src } => {
                write!(f, "{:WIDTH$} {src}", "return-early")
            }
            Instruction::Return { src } => {
                write!(f, "{:WIDTH$} {src}", "return")
            }
        }
    }
}

struct FmtDecl<'a>(DeclId, &'a str);

impl<'a> FmtDecl<'a> {
    fn new(engine_state: &'a EngineState, decl_id: DeclId) -> Self {
        FmtDecl(decl_id, engine_state.get_decl(decl_id).name())
    }
}

impl fmt::Display for FmtDecl<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "decl {} {:?}", self.0.get(), self.1)
    }
}

/// Formats a [`ParserInfo`] value for `view ir`.
struct FmtParserInfo<'a>(&'a EngineState, &'a ParserInfo);

impl fmt::Display for FmtParserInfo<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.1 {
            ParserInfo::Flag => write!(f, "flag"),
            ParserInfo::BlockId(block_id) => write!(f, "block({})", block_id.get()),
            ParserInfo::DeclId(decl_id) => write!(f, "{}", FmtDecl::new(self.0, *decl_id)),
            ParserInfo::Path(path) => write!(f, "{path:?}"),
            ParserInfo::Var(var_id) => write!(f, "{}", FmtVar::new(self.0, *var_id)),
            ParserInfo::ImportPattern(pattern) => {
                let name = |name: &[u8]| format!("{:?}", String::from_utf8_lossy(name));
                write!(f, "import {}", name(&pattern.head.name))?;
                for member in &pattern.members {
                    match member {
                        ImportPatternMember::Glob { .. } => write!(f, " *")?,
                        ImportPatternMember::Name { name: member, .. } => {
                            write!(f, " {}", name(member))?
                        }
                        ImportPatternMember::List { names } => {
                            let names: Vec<_> = names.iter().map(|(n, _)| name(n)).collect();
                            write!(f, " [{}]", names.join(", "))?
                        }
                    }
                }
                Ok(())
            }
            ParserInfo::Overlay(Some(module_id)) => write!(f, "module({})", module_id.get()),
            ParserInfo::Overlay(None) => write!(f, "module(none)"),
        }
    }
}

struct FmtVar<'a>(VarId, Option<&'a str>);

impl<'a> FmtVar<'a> {
    fn new(engine_state: &'a EngineState, var_id: VarId) -> Self {
        // Search for the name of the variable
        let name: Option<&str> = engine_state
            .active_overlays(&[])
            .flat_map(|overlay| overlay.vars.iter())
            .find(|(_, v)| **v == var_id)
            .map(|(k, _)| std::str::from_utf8(k).unwrap_or("<utf-8 error>"));
        FmtVar(var_id, name)
    }
}

impl fmt::Display for FmtVar<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(name) = self.1 {
            write!(f, "var {} {:?}", self.0.get(), name)
        } else {
            write!(f, "var {}", self.0.get())
        }
    }
}

impl fmt::Display for RedirectMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RedirectMode::Pipe => write!(f, "pipe"),
            RedirectMode::PipeRaw => write!(f, "pipe raw"),
            RedirectMode::PipeSeparate => write!(f, "pipe separate"),
            RedirectMode::Value => write!(f, "value"),
            RedirectMode::Null => write!(f, "null"),
            RedirectMode::Inherit => write!(f, "inherit"),
            RedirectMode::Print => write!(f, "print"),
            RedirectMode::File { file_num } => write!(f, "file({file_num})"),
            RedirectMode::Caller => write!(f, "caller"),
        }
    }
}

struct FmtData<'a>(&'a [u8], DataSlice);

impl fmt::Display for FmtData<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = &self.0[self.1];
        if let Ok(s) = std::str::from_utf8(bytes) {
            // Write as string
            write!(f, "{s:?}")
        } else {
            // Write as byte array
            write!(f, "0x{bytes:x?}")
        }
    }
}

struct FmtLiteral<'a> {
    literal: &'a Literal,
    data: &'a [u8],
}

impl fmt::Display for FmtLiteral<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.literal {
            Literal::Bool(b) => write!(f, "bool({b:?})"),
            Literal::Int(i) => write!(f, "int({i:?})"),
            Literal::Float(fl) => write!(f, "float({fl:?})"),
            Literal::Filesize(q) => write!(f, "filesize({q}b)"),
            Literal::Duration(q) => write!(f, "duration({q}ns)"),
            Literal::Binary(b) => write!(f, "binary({})", FmtData(self.data, *b)),
            Literal::Block(id) => write!(f, "block({})", id.get()),
            Literal::Closure(id) => write!(f, "closure({})", id.get()),
            Literal::RowCondition(id) => write!(f, "row_condition({})", id.get()),
            Literal::Range {
                start,
                step,
                end,
                inclusion,
            } => write!(f, "range({start}, {step}, {end}, {inclusion:?})"),
            Literal::List { capacity } => write!(f, "list(capacity = {capacity})"),
            Literal::Record { capacity } => write!(f, "record(capacity = {capacity})"),
            Literal::Filepath { val, no_expand } => write!(
                f,
                "filepath({}, no_expand = {no_expand:?})",
                FmtData(self.data, *val)
            ),
            Literal::Directory { val, no_expand } => write!(
                f,
                "directory({}, no_expand = {no_expand:?})",
                FmtData(self.data, *val)
            ),
            Literal::GlobPattern { val, no_expand } => write!(
                f,
                "glob-pattern({}, no_expand = {no_expand:?})",
                FmtData(self.data, *val)
            ),
            Literal::String(s) => write!(f, "string({})", FmtData(self.data, *s)),
            Literal::RawString(rs) => write!(f, "raw-string({})", FmtData(self.data, *rs)),
            Literal::CellPath(p) => write!(f, "cell-path({p})"),
            Literal::Date(dt) => write!(f, "date({dt})"),
            Literal::Nothing => write!(f, "nothing"),
            Literal::Empty => write!(f, "empty"),
        }
    }
}

struct FmtPattern<'a> {
    engine_state: &'a EngineState,
    pattern: &'a Pattern,
}

impl fmt::Display for FmtPattern<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.pattern {
            Pattern::Record(bindings) => {
                f.write_str("{")?;
                for (index, (name, pattern)) in bindings.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    let pattern = FmtPattern {
                        engine_state: self.engine_state,
                        pattern: &pattern.pattern,
                    };
                    // A `..$rest` entry has no field name.
                    if matches!(pattern.pattern, Pattern::Rest(_)) {
                        write!(f, "{pattern}")?;
                    } else if nu_utils::needs_quoting(name) {
                        // Escape line breaks as well so a key cannot split an instruction.
                        write!(f, "{name:?}: {pattern}")?;
                    } else {
                        write!(f, "{name}: {pattern}")?;
                    }
                }
                f.write_str("}")
            }
            Pattern::List(bindings) => {
                f.write_str("[")?;
                for (index, pattern) in bindings.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(
                        f,
                        "{}",
                        FmtPattern {
                            engine_state: self.engine_state,
                            pattern: &pattern.pattern
                        }
                    )?;
                }
                f.write_str("]")
            }
            Pattern::Value(value) => {
                f.write_str(&value.to_parsable_string(", ", &self.engine_state.config))
            }
            Pattern::Range(range) => write!(f, "{range}"),
            Pattern::Variable(var_id) => {
                let variable = FmtVar::new(self.engine_state, *var_id);
                write!(f, "{variable}")
            }
            Pattern::Or(patterns) => {
                for (index, pattern) in patterns.iter().enumerate() {
                    if index > 0 {
                        f.write_str(" | ")?;
                    }
                    write!(
                        f,
                        "{}",
                        FmtPattern {
                            engine_state: self.engine_state,
                            pattern: &pattern.pattern
                        }
                    )?;
                }
                Ok(())
            }
            Pattern::Rest(var_id) => {
                let variable = FmtVar::new(self.engine_state, *var_id);
                write!(f, "..{variable}")
            }
            Pattern::Optional { pattern, default } => {
                let pattern = FmtPattern {
                    engine_state: self.engine_state,
                    pattern: &pattern.pattern,
                };
                match default {
                    Some(default) => write!(
                        f,
                        "{pattern} = {}",
                        default.to_parsable_string(", ", &self.engine_state.config)
                    ),
                    None => write!(f, "{pattern}?"),
                }
            }
            Pattern::IgnoreRest => f.write_str(".."),
            Pattern::IgnoreValue => f.write_str("_"),
            Pattern::Garbage => f.write_str("<garbage>"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Span, ast::MatchPattern};

    #[test]
    fn binary_literal_only_shows_its_own_bytes() {
        let data = b"before\xff\x80after";
        let literal = Literal::Binary(DataSlice { start: 6, len: 2 });
        let display = FmtLiteral {
            literal: &literal,
            data,
        };
        assert_eq!(display.to_string(), "binary(0x[ff, 80])");
    }

    #[test]
    fn data_format_depends_on_the_slice_not_the_pool() {
        let data = b"\xfftext\x80";
        for (start, len, expected) in [
            (0, 1, "0x[ff]"),
            (1, 4, r#""text""#),
            (5, 1, "0x[80]"),
            (6, 0, r#""""#),
        ] {
            assert_eq!(
                FmtData(data, DataSlice { start, len }).to_string(),
                expected
            );
        }
    }

    fn field(name: &str, pattern: Pattern) -> (String, MatchPattern) {
        (
            name.into(),
            MatchPattern {
                pattern,
                span: Span::unknown(),
            },
        )
    }

    #[test]
    fn record_pattern_distinguishes_field_names_from_syntax() {
        let engine_state = EngineState::new();
        let pattern = Pattern::Record(vec![
            field("plain", Pattern::IgnoreValue),
            field("first name", Pattern::IgnoreValue),
            field("a: _, b", Pattern::IgnoreValue),
            field("", Pattern::IgnoreValue),
        ]);
        let display = FmtPattern {
            engine_state: &engine_state,
            pattern: &pattern,
        };
        assert_eq!(
            display.to_string(),
            r#"{plain: _, "first name": _, "a: _, b": _, "": _}"#
        );
    }

    #[test]
    fn nested_pattern_keeps_quotes_and_line_breaks_inside_one_instruction() {
        let engine_state = EngineState::new();
        let inner = Pattern::Record(vec![field("a\n\"b", Pattern::IgnoreValue)]);
        let pattern = Pattern::Record(vec![field("nested", inner)]);
        let display = FmtPattern {
            engine_state: &engine_state,
            pattern: &pattern,
        };
        assert_eq!(display.to_string(), r#"{nested: {"a\n\"b": _}}"#);
    }
}
