#![allow(unused_assignments)]
use crate::{ShellError, Span, Type, ast::RedirectionSource, did_you_mean};
use miette::{Diagnostic, LabeledSpan};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    fmt::Display,
    str::{Utf8Error, from_utf8},
};
use thiserror::Error;

#[derive(Clone, Debug, Error, Diagnostic, Serialize, Deserialize, PartialEq)]
pub enum ParseError {
    /// The parser encountered unexpected tokens, when the code should have
    /// finished. You should remove these or finish adding what you intended
    /// to add.
    #[error("Extra tokens in code.")]
    #[diagnostic(
        code(nu::parser::extra_tokens),
        help(
            "Remove the unexpected tokens, or check for a missing operator, delimiter, or newline above."
        )
    )]
    ExtraTokens(#[label = "extra tokens"] Span),

    #[error("Invalid characters after closing delimiter")]
    #[diagnostic(
        code(nu::parser::extra_token_after_closing_delimiter),
        help("Remove these characters, or check that a delimiter closed too early above.")
    )]
    ExtraTokensAfterClosingDelimiter(#[label = "invalid characters"] Span),

    #[error("Extra positional argument.")]
    #[diagnostic(code(nu::parser::extra_positional), help("Usage: {0}"))]
    ExtraPositional(String, #[label = "extra positional argument"] Span),

    #[error("Required positional parameter after optional parameter")]
    #[diagnostic(code(nu::parser::required_after_optional))]
    RequiredAfterOptional(
        String,
        #[label = "required parameter {0} after optional parameter"] Span,
    ),

    /// A positional parameter follows the rest parameter, which takes every remaining
    /// positional argument.
    #[error("Positional parameter after the rest parameter.")]
    #[diagnostic(
        code(nu::parser::positional_after_rest),
        help(
            "The rest parameter takes all remaining positional arguments, so it must be the last positional parameter. Flags can still follow it."
        )
    )]
    PositionalAfterRest(
        String,
        #[label = "parameter {0} after the rest parameter"] Span,
    ),

    /// Two parameters or flags of a signature share a name, or two flags share a short flag.
    ///
    /// - `0`: the repeated name as written (`a`, `--name`, `-n`)
    /// - `1`: span of the repeat
    /// - `2`: span of the first use
    #[error("Duplicate parameter or flag.")]
    #[diagnostic(
        code(nu::parser::duplicate_parameter),
        help(
            "Each parameter and flag needs its own name, and each short flag its own letter. A long flag's variable replaces `-` with `_`, so `--foo-bar` and `foo_bar` clash."
        )
    )]
    DuplicateParameter(
        String,
        #[label(primary, "`{0}` uses a name that is already taken")] Span,
        #[label("first used here")] Span,
    ),

    #[error("Unexpected end of code.")]
    #[diagnostic(code(nu::parser::unexpected_eof))]
    UnexpectedEof(String, #[label("expected closing {0}")] Span),

    /// A delimiter was opened but never closed.
    ///
    /// - `0`: expected closer (e.g. `"}"`, `"]"`, `")"`, or a raw string's `'##`)
    /// - `1`: span of the **opening** delimiter
    /// - `2`: span where the closer was expected (primary — often mid-file or EOF)
    /// - `3`: help text (generic or heuristic structure hint)
    ///
    /// Primary label is the **expected closer** location so a deleted `}` near
    /// line N points the user at (or near) line N, not only at a distant opener.
    #[error("Unclosed delimiter.")]
    #[diagnostic(code(nu::parser::unclosed_delimiter), help("{3}"))]
    Unclosed(
        Cow<'static, str>,
        #[label("unclosed — opens here (need `{0}`)")] Span,
        #[label(primary, "expected `{0}` here")] Span,
        String,
    ),

    /// A closer appeared without a matching opener (or mismatched kind).
    ///
    /// - `0` / `1`: open and close delimiter characters (e.g. `"{"`, `"}"`)
    /// - `2`: span of the unexpected closer (primary label)
    /// - `3`: help text
    #[error("Unbalanced delimiter.")]
    #[diagnostic(code(nu::parser::unbalanced_delimiter), help("{3}"))]
    Unbalanced(
        &'static str,
        &'static str,
        #[label("unexpected `{1}` (unbalanced with `{0}`)")] Span,
        String,
    ),

    #[error("Parse mismatch: expected {0}.")]
    #[diagnostic(
        code(nu::parser::parse_mismatch),
        help(
            "Check the syntax around this position — a typo, missing delimiter, or wrong separator is common."
        )
    )]
    Expected(&'static str, #[label("expected {0}")] Span),

    #[error("Parse mismatch: expected {0}.")]
    #[diagnostic(
        code(nu::parser::parse_mismatch_with_full_string_msg),
        help(
            "Check the syntax around this position — a typo, missing delimiter, or wrong separator is common."
        )
    )]
    ExpectedWithStringMsg(String, #[label("expected {0}")] Span),

    #[error("Parse mismatch: expected {0}.")]
    #[diagnostic(
        code(nu::parser::parse_mismatch_with_did_you_mean),
        help(
            "Check the syntax around this position — a typo, missing delimiter, or wrong separator is common."
        )
    )]
    ExpectedWithDidYouMean(&'static str, DidYouMean, #[label("expected {0}. {1}")] Span),

    #[error("Command does not support {0} input.")]
    #[diagnostic(code(nu::parser::input_type_mismatch))]
    InputMismatch(String, #[label("command doesn't support {0} input")] Span),

    #[error("Command output doesn't match {0}.")]
    #[diagnostic(code(nu::parser::output_type_mismatch))]
    OutputMismatch(
        String,
        String,
        #[label("expected {0}, but command outputs {1}")] Span,
    ),

    #[error("Type mismatch during operation.")]
    #[diagnostic(code(nu::parser::type_mismatch))]
    Mismatch(String, String, #[label("expected {0}, found {1}")] Span), // expected, found, span

    #[error("The '&&' operator is not supported in Nushell")]
    #[diagnostic(
        code(nu::parser::shell_andand),
        help("use ';' instead of the shell '&&', or 'and' instead of the boolean '&&'")
    )]
    ShellAndAnd(#[label("instead of '&&', use ';' or 'and'")] Span),

    #[error("The '||' operator is not supported in Nushell")]
    #[diagnostic(
        code(nu::parser::shell_oror),
        help("use 'try' instead of the shell '||', or 'or' instead of the boolean '||'")
    )]
    ShellOrOr(#[label("instead of '||', use 'try' or 'or'")] Span),

    #[error("The '2>' shell operation is 'err>' in Nushell.")]
    #[diagnostic(code(nu::parser::shell_err))]
    ShellErrRedirect(#[label("use 'err>' instead of '2>' in Nushell")] Span),

    #[error("The '2>&1' shell operation is 'out+err>' in Nushell.")]
    #[diagnostic(
        code(nu::parser::shell_outerr),
        help("Nushell redirection will write all of stdout before stderr.")
    )]
    ShellOutErrRedirect(#[label("use 'out+err>' instead of '2>&1' in Nushell")] Span),

    #[error("Multiple redirections provided for {0}.")]
    #[diagnostic(code(nu::parser::multiple_redirections))]
    MultipleRedirections(
        RedirectionSource,
        #[label = "first redirection"] Span,
        #[label = "second redirection"] Span,
    ),

    #[error("Unexpected redirection.")]
    #[diagnostic(code(nu::parser::unexpected_redirection))]
    UnexpectedRedirection {
        #[label = "redirecting nothing"]
        span: Span,
    },

    /// One or more of the values have types not supported by the operator.
    #[error("The '{op}' operator does not work on values of type '{unsupported}'.")]
    #[diagnostic(code(nu::parser::operator_unsupported_type))]
    OperatorUnsupportedType {
        op: &'static str,
        unsupported: Type,
        #[label = "does not support '{unsupported}'"]
        op_span: Span,
        #[label("{unsupported}")]
        unsupported_span: Span,
        #[help]
        help: Option<&'static str>,
    },

    /// The operator supports the types of both values, but not the specific combination of their types.
    #[error("Types '{lhs}' and '{rhs}' are not compatible for the '{op}' operator.")]
    #[diagnostic(code(nu::parser::operator_incompatible_types))]
    OperatorIncompatibleTypes {
        op: &'static str,
        lhs: Type,
        rhs: Type,
        #[label = "does not operate between '{lhs}' and '{rhs}'"]
        op_span: Span,
        #[label("{lhs}")]
        lhs_span: Span,
        #[label("{rhs}")]
        rhs_span: Span,
        #[help]
        help: Option<&'static str>,
    },

    #[error("Capture of mutable variable.")]
    #[diagnostic(code(nu::parser::expected_keyword))]
    CaptureOfMutableVar(#[label("capture of mutable variable")] Span),

    /// A record or table literal names the same field or column twice. The parse-time
    /// counterpart of `ShellError::ColumnDefinedTwice`, for keys written as literals.
    #[error("Record field or table column used twice: {0}")]
    #[diagnostic(code(nu::parser::column_defined_twice))]
    ColumnDefinedTwice(
        String,
        #[label(primary, "field redefined here")] Span,
        #[label("field first defined here")] Span,
    ),

    #[error("Expected keyword.")]
    #[diagnostic(code(nu::parser::expected_keyword))]
    ExpectedKeyword(String, #[label("expected {0}")] Span),

    #[error("Unexpected keyword.")]
    #[diagnostic(
        code(nu::parser::unexpected_keyword),
        help("'{0}' keyword is allowed only in a module.")
    )]
    UnexpectedKeyword(String, #[label("unexpected {0}")] Span),

    #[error("Module `{0}` has a `main` command but `{0}` is a built-in parser keyword.")]
    #[diagnostic(
        code(nu::parser::keyword_shadow_module_main),
        help(
            "The `main` command cannot be invoked because `{0}` is intercepted by the parser. Either rename the module file, or remove `export def main` and use `use {0}.nu *` to import other commands."
        )
    )]
    KeywordShadowModuleMain(String, #[label("`{0}` is a parser keyword")] Span),

    #[error("Can't create alias to parser keyword.")]
    #[diagnostic(
        code(nu::parser::cant_alias_keyword),
        help("Only the following keywords can be aliased: {0}.")
    )]
    CantAliasKeyword(String, #[label("not supported in alias")] Span),

    #[error("Can't create alias to expression.")]
    #[diagnostic(
        code(nu::parser::cant_alias_expression),
        help("Only command calls can be aliased.")
    )]
    CantAliasExpression(String, #[label("aliasing {0} is not supported")] Span),

    #[error("Unknown operator")]
    #[diagnostic(code(nu::parser::unknown_operator), help("{1}"))]
    UnknownOperator(
        &'static str,
        &'static str,
        #[label("Operator '{0}' not supported")] Span,
    ),

    #[error("Statement used in pipeline.")]
    #[diagnostic(
        code(nu::parser::unexpected_keyword),
        help(
            "'{0}' keyword is not allowed in pipeline. Use '{0}' by itself, outside of a pipeline."
        )
    )]
    BuiltinCommandInPipeline(String, #[label("not allowed in pipeline")] Span),

    /// `source` is used inside a pipeline.
    ///
    /// Separate from [`ParseError::BuiltinCommandInPipeline`] so that the help can point
    /// at `run`, which runs a script as part of a pipeline.
    #[error("Statement used in pipeline.")]
    #[diagnostic(
        code(nu::parser::unexpected_keyword),
        help(
            "'source' keyword is not allowed in pipeline. Use 'source' by itself, outside of a pipeline, or use 'run <file>' to run a script as part of a pipeline, in an isolated scope."
        )
    )]
    SourceInPipeline(#[label("not allowed in pipeline")] Span),

    #[error("{0} statement used in pipeline.")]
    #[diagnostic(
        code(nu::parser::unexpected_keyword),
        help(
            "Assigning '{1}' to '{2}' does not produce a value to be piped. If the pipeline result is meant to be assigned to '{2}', use '{0} {2} = ({1} | ...)'."
        )
    )]
    AssignInPipeline(String, String, String, #[label("'{0}' in pipeline")] Span),

    #[error("`{0}` used as variable name.")]
    #[diagnostic(
        code(nu::parser::name_is_builtin_var),
        help(
            "'{0}' is the name of a builtin Nushell variable and cannot be used as a variable name"
        )
    )]
    NameIsBuiltinVar(String, #[label("already a builtin variable")] Span),

    #[error("Can't use parser keyword `{0}` as {1} name.")]
    #[diagnostic(
        code(nu::parser::name_is_keyword),
        help(
            "Parser keywords cannot be shadowed (including via module exports and `use *`). Choose a different {1} name so language constructs keep working."
        )
    )]
    NameIsKeyword(String, String, #[label("'{0}' is a parser keyword")] Span),

    #[error("Can't hide parser keyword `{0}`.")]
    #[diagnostic(
        code(nu::parser::cant_hide_keyword),
        help("Parser keywords cannot be hidden so language constructs keep working.")
    )]
    CantHideKeyword(String, #[label("'{0}' is a parser keyword")] Span),

    #[error("Incorrect value")]
    #[diagnostic(code(nu::parser::incorrect_value), help("{2}"))]
    IncorrectValue(String, #[label("unexpected {0}")] Span, String),

    #[error("Invalid binary string.")]
    #[diagnostic(code(nu::parser::invalid_binary_string), help("{1}"))]
    InvalidBinaryString(#[label("invalid binary string")] Span, String),

    #[error("Multiple rest params.")]
    #[diagnostic(code(nu::parser::multiple_rest_params))]
    MultipleRestParams(#[label = "multiple rest params"] Span),

    #[error("Variable not found.")]
    #[diagnostic(code(nu::parser::variable_not_found))]
    VariableNotFound(DidYouMean, #[label = "variable not found. {0}"] Span),

    #[error("Use $env.{0} instead of ${0}.")]
    #[diagnostic(code(nu::parser::env_var_not_var))]
    EnvVarNotVar(String, #[label = "use $env.{0} instead of ${0}"] Span),

    #[error("Variable name not supported.")]
    #[diagnostic(code(nu::parser::variable_not_valid))]
    VariableNotValid(#[label = "variable name can't contain spaces or quotes"] Span),

    /// `else` was used as a command, usually because it was put on a new line after the closing
    /// `}` of the `if` block instead of directly after it.
    #[error("`else` must directly follow the closing `}}` of an `if` block.")]
    #[diagnostic(
        code(nu::parser::else_on_new_line),
        help("Put `else` right after the `}}` that closes the `if` block: `}} else {{ ... }}`.")
    )]
    ElseOnNewLine(#[label("`else` cannot start a new statement")] Span),

    /// A variable name, such as a `def` parameter or a `let` binding, contains a character that is
    /// not allowed, or is empty.
    #[error("Invalid name.")]
    #[diagnostic(code(nu::parser::invalid_variable_name), help("{2}"))]
    InvalidVariableName(#[label("{1}")] Span, String, String),

    #[error("Alias name not supported.")]
    #[diagnostic(code(nu::parser::variable_not_valid))]
    AliasNotValid(
        #[label = "alias name must not be a number, a filesize, a duration, a datetime, a binary literal or a range, contain #, ^, or %, or use whitespace other than single spaces between words"]
         Span,
    ),

    #[error("Command name not supported.")]
    #[diagnostic(code(nu::parser::variable_not_valid))]
    CommandDefNotValid(
        #[label = "command name can't be a number, a filesize, a duration, a datetime, a binary literal or a range, contain #, ^, or %, or have whitespace other than single spaces between words"]
         Span,
    ),

    #[error("Module not found.")]
    #[diagnostic(
        code(nu::parser::module_not_found),
        help(
            "module files and their paths must be available before your script is run as parsing occurs before anything is evaluated"
        )
    )]
    ModuleNotFound(#[label = "module {1} not found"] Span, String),

    #[error("Missing mod.nu file.")]
    #[diagnostic(
        code(nu::parser::module_missing_mod_nu_file),
        help(
            "Directory {0} is missing a mod.nu file.\n\nWhen importing a directory as a Nushell module, it needs to contain a mod.nu file (can be empty). Alternatively, you can use .nu files in the directory as modules individually."
        )
    )]
    ModuleMissingModNuFile(
        String,
        #[label = "module directory is missing a mod.nu file"] Span,
    ),

    #[error("Circular import.")]
    #[diagnostic(code(nu::parser::circular_import), help("{0}"))]
    CircularImport(String, #[label = "detected circular import"] Span),

    #[error("Can't export {0} named same as the module.")]
    #[diagnostic(
        code(nu::parser::named_as_module),
        help(
            "Module {1} can't export {0} named the same as the module. Either change the module name, or export `{2}` {0}."
        )
    )]
    NamedAsModule(
        String,
        String,
        String,
        #[label = "can't export from module {1}"] Span,
    ),

    #[error("Module already contains 'main' command.")]
    #[diagnostic(
        code(nu::parser::module_double_main),
        help("Tried to add 'main' command to module '{0}' but it has already been added.")
    )]
    ModuleDoubleMain(
        String,
        #[label = "module '{0}' already contains 'main'"] Span,
    ),

    #[error("Can't export alias defined as 'main'.")]
    #[diagnostic(
        code(nu::parser::export_main_alias_not_allowed),
        help(
            "Exporting aliases as 'main' is not allowed. Either rename the alias or convert it to a custom command."
        )
    )]
    ExportMainAliasNotAllowed(#[label = "can't export from module"] Span),

    #[error("Active overlay not found.")]
    #[diagnostic(code(nu::parser::active_overlay_not_found))]
    ActiveOverlayNotFound(#[label = "not an active overlay"] Span),

    #[error("Overlay prefix mismatch.")]
    #[diagnostic(
        code(nu::parser::overlay_prefix_mismatch),
        help(
            "Overlay {0} already exists {1} a prefix. To add it again, do it {1} the --prefix flag."
        )
    )]
    OverlayPrefixMismatch(
        String,
        String,
        #[label = "already exists {1} a prefix"] Span,
    ),

    #[error("Cannot remove the last overlay.")]
    #[diagnostic(
        code(nu::parser::cant_remove_last_overlay),
        help("At least one overlay must always be active.")
    )]
    CantRemoveLastOverlay(#[label = "this is the last overlay, can't remove it"] Span),

    #[error("Cannot hide default overlay.")]
    #[diagnostic(
        code(nu::parser::cant_hide_default_overlay),
        help("'{0}' is a default overlay. Default overlays cannot be hidden.")
    )]
    CantHideDefaultOverlay(String, #[label = "can't hide overlay"] Span),

    #[error("Cannot add overlay.")]
    #[diagnostic(code(nu::parser::cant_add_overlay_help), help("{0}"))]
    CantAddOverlayHelp(String, #[label = "cannot add this overlay"] Span),

    #[error("Duplicate command definition within a block.")]
    #[diagnostic(code(nu::parser::duplicate_command_def))]
    DuplicateCommandDef(#[label = "defined more than once"] Span),

    #[error("Unknown command.")]
    #[diagnostic(
        code(nu::parser::unknown_command),
        // TODO: actual suggestions like "Did you mean `foo`?"
    )]
    UnknownCommand(#[label = "unknown command"] Span),

    #[error("Non-UTF8 string.")]
    #[diagnostic(code(nu::parser::non_utf8))]
    NonUtf8(#[label = "non-UTF8 string"] Span),

    /// Input is nested deeper than the parser's recursion limit.
    #[error("Nesting level too deep.")]
    #[diagnostic(
        code(nu::parser::nesting_too_deep),
        help("Reduce the nesting depth of blocks, lists, records, types, patterns, or bindings.")
    )]
    NestingTooDeep(#[label("nested too deeply")] Span),

    #[error("The `{0}` command doesn't have flag `{1}`.")]
    #[diagnostic(code(nu::parser::unknown_flag), help("{3}"))]
    UnknownFlag(String, String, #[label = "unknown flag"] Span, String),

    #[error("Unknown type.")]
    #[diagnostic(
        code(nu::parser::unknown_type),
        help(
            "check the spelling; a type alias must be defined with `type Name = <type>` above this line, or imported with `use <module> Name`"
        )
    )]
    UnknownType(#[label = "unknown type"] Span),

    /// A type alias was used above its `type` statement.
    ///
    /// ## Resolution
    ///
    /// Type aliases are visible from their definition onwards, like `alias` and `const`. Move the
    /// `type` statement above the first use.
    #[error("Type alias `{0}` is used before its definition.")]
    #[diagnostic(
        code(nu::parser::type_alias_used_before_definition),
        help("move the `type` statement above its first use")
    )]
    TypeAliasUsedBeforeDefinition(
        String,
        #[label(primary, "used here")] Span,
        #[label("defined here")] Span,
    ),

    /// The right-hand side of a `type` statement refers to the alias it defines.
    #[error("Type alias `{0}` refers to itself.")]
    #[diagnostic(
        code(nu::parser::type_alias_self_reference),
        help("type aliases can't be recursive")
    )]
    TypeAliasSelfReference(String, #[label("refers to itself")] Span),

    /// Syntax of the completion language that only an `extern` (or a `type`) can use was written
    /// in a `def`.
    #[error("{what} are only available in `extern`.")]
    #[diagnostic(
        code(nu::parser::extern_only_syntax),
        help("`def` parameters bind variables; declare another program's arguments with `extern`")
    )]
    ExternOnlySyntax {
        what: &'static str,
        #[label("only in `extern`")]
        span: Span,
    },

    /// A table source names a column its table doesn't have.
    #[error("`{source_name}` has no column `{column}`.")]
    #[diagnostic(
        code(nu::parser::unknown_source_column),
        help("its columns are: {columns}")
    )]
    UnknownSourceColumn {
        source_name: String,
        column: String,
        columns: String,
        #[label("unknown column")]
        span: Span,
    },

    /// A source column joins a named hole of another type.
    #[error(
        "Column `{column}` of `{source_name}` is {column_type}, but the hole `{column}` is {hole_type}."
    )]
    #[diagnostic(
        code(nu::parser::join_type_mismatch),
        help("rows are narrowed by the hole named like the column, so their types must agree")
    )]
    JoinTypeMismatch {
        source_name: String,
        column: String,
        column_type: String,
        hole_type: String,
        #[label(primary, "this source")]
        span: Span,
        #[label("the hole")]
        hole: Span,
    },

    /// A section's route names a flag its parent `extern` doesn't declare.
    #[error("`{parent}` declares no flag `{flag}`.")]
    #[diagnostic(
        code(nu::parser::route_flag_not_declared),
        help(
            "a section such as `\"{parent} {flag} value\"` opens when its parent's flag has that value"
        )
    )]
    RouteFlagNotDeclared {
        parent: String,
        flag: String,
        #[label("not a flag of `{parent}`")]
        span: Span,
    },

    /// A provider has a parameter that no hole or flag of the declaration binds.
    #[error("Parameter `{param}` of `{provider}` is bound to nothing.")]
    #[diagnostic(
        code(nu::parser::unbound_provider_parameter),
        help(
            "a provider's parameters are bound by name to the holes and flags of the declaration and of its parent commands"
        )
    )]
    UnboundProviderParameter {
        provider: String,
        param: String,
        #[label("`{param}` has no hole or flag of that name")]
        span: Span,
    },

    /// Two parts of a word follow each other and nothing marks where the first ends: two `text`
    /// holes, or a `string` a command offers before another such part.
    #[error("Two parts of a word in a row, and nothing says where the first ends.")]
    #[diagnostic(
        code(nu::parser::adjacent_parts),
        help(
            "put a literal between them; parts that are words of their own are parameters, \
             written in parentheses: `type name = ( … )`"
        )
    )]
    AdjacentParts(#[label("nothing marks where the part before this one ends")] Span),

    /// A part of the completion language that isn't written correctly.
    #[error("{0}")]
    #[diagnostic(code(nu::parser::invalid_sequence))]
    InvalidSequence(String, #[label("{2}")] Span, String, #[help] Option<String>),

    /// A `type` statement tried to define a built-in type name, which the parser always reads as
    /// the built-in type.
    #[error("`{0}` is a built-in type.")]
    #[diagnostic(
        code(nu::parser::type_alias_shadows_builtin),
        help("choose a name that isn't a built-in type")
    )]
    TypeAliasShadowsBuiltin(String, #[label("built-in type")] Span),

    #[error("Type alias name not valid.")]
    #[diagnostic(code(nu::parser::type_alias_name_not_valid))]
    TypeAliasNameNotValid(
        #[label = "a type alias name starts with a letter or `_` and continues with letters, digits, `_` and `-`"]
         Span,
    ),

    #[error("Type alias `{0}` takes no type parameters.")]
    #[diagnostic(code(nu::parser::type_alias_with_params))]
    TypeAliasWithParams(String, #[label("unexpected type parameters")] Span),

    /// A `type` statement has a name but no `=` after it, as in `type ls`.
    ///
    /// ## Resolution
    ///
    /// Write `type Name = <type>`. In Bash and cmd.exe, `type ls` shows what the command `ls`
    /// is; in Nushell, that's `which ls`, and an external `type` program runs as `^type ls`.
    #[error("Missing `=` in type alias.")]
    #[diagnostic(code(nu::parser::type_alias_missing_equals), help("{help}"))]
    TypeAliasMissingEquals {
        help: String,
        #[label("expected `=` and a type after this name")]
        span: Span,
    },

    #[error("Missing flag argument.")]
    #[diagnostic(code(nu::parser::missing_flag_param))]
    MissingFlagParam(String, #[label = "flag missing {0} argument"] Span),

    #[error("Only the last flag in a short flag batch can take an argument.")]
    #[diagnostic(code(nu::parser::only_last_flag_in_batch_can_take_arg))]
    OnlyLastFlagInBatchCanTakeArg(#[label = "only the last flag can take args"] Span),

    #[error("Missing required positional argument.")]
    #[diagnostic(
        code(nu::parser::missing_positional),
        help("Usage: {2}. Use `--help` for more information.")
    )]
    MissingPositional(String, #[label("missing {0}")] Span, String),

    #[error("Missing argument to `{1}`.")]
    #[diagnostic(code(nu::parser::keyword_missing_arg))]
    KeywordMissingArgument(
        String,
        String,
        #[label("missing {0} value that follows {1}")] Span,
    ),

    #[error("Missing type.")]
    #[diagnostic(code(nu::parser::missing_type))]
    MissingType(#[label = "expected type"] Span),

    #[error("Type mismatch.")]
    #[diagnostic(code(nu::parser::type_mismatch))]
    TypeMismatch(Type, Type, #[label("expected {0}, found {1}")] Span), // expected, found, span

    #[error("Type mismatch.")]
    #[diagnostic(code(nu::parser::type_mismatch_help), help("{3}"))]
    TypeMismatchHelp(Type, Type, #[label("expected {0}, found {1}")] Span, String), // expected, found, span, help

    #[error("Missing required flag.")]
    #[diagnostic(code(nu::parser::missing_required_flag))]
    MissingRequiredFlag(String, #[label("missing required flag {0}")] Span),

    #[error("Incomplete math expression.")]
    #[diagnostic(code(nu::parser::incomplete_math_expression))]
    IncompleteMathExpression(#[label = "incomplete math expression"] Span),

    #[error("Unknown state.")]
    #[diagnostic(code(nu::parser::unknown_state))]
    UnknownState(String, #[label("{0}")] Span),

    #[error("Internal error.")]
    #[diagnostic(code(nu::parser::unknown_state))]
    InternalError(String, #[label("{0}")] Span),

    #[error("Parser incomplete.")]
    #[diagnostic(code(nu::parser::parser_incomplete))]
    IncompleteParser(#[label = "parser support missing for this expression"] Span),

    #[error("Rest parameter needs a name.")]
    #[diagnostic(code(nu::parser::rest_needs_name))]
    RestNeedsName(#[label = "needs a parameter name"] Span),

    #[error("Parameter not correct type.")]
    #[diagnostic(code(nu::parser::parameter_mismatch_type))]
    ParameterMismatchType(
        String,
        String,
        String,
        #[label = "parameter {0} needs to be '{1}' instead of '{2}'"] Span,
    ),

    #[error("Default values should be constant expressions.")]
    #[diagnostic(code(nu::parser::non_constant_default_value))]
    NonConstantDefaultValue(#[label = "expected a constant value"] Span),

    #[error("Extra columns.")]
    #[diagnostic(code(nu::parser::extra_columns))]
    ExtraColumns(
        usize,
        #[label("expected {0} column{}", if *.0 == 1 { "" } else { "s" })] Span,
    ),

    #[error("Missing columns.")]
    #[diagnostic(code(nu::parser::missing_columns))]
    MissingColumns(
        usize,
        #[label("expected {0} column{}", if *.0 == 1 { "" } else { "s" })] Span,
    ),

    #[error("{0}")]
    #[diagnostic(code(nu::parser::assignment_mismatch))]
    AssignmentMismatch(String, String, #[label("{1}")] Span),

    #[error("Wrong import pattern structure.")]
    #[diagnostic(code(nu::parser::wrong_import_pattern))]
    WrongImportPattern(String, #[label = "{0}"] Span),

    #[error("Export not found.")]
    #[diagnostic(code(nu::parser::export_not_found))]
    ExportNotFound(#[label = "could not find imports"] Span),

    #[error("File not found")]
    #[diagnostic(
        code(nu::parser::sourced_file_not_found),
        help("sourced files need to be available before your script is run")
    )]
    SourcedFileNotFound(String, #[label("File not found: {0}")] Span),

    #[error("Script file is too large to load with `run`")]
    #[diagnostic(
        code(nu::parser::script_file_too_large),
        help(
            "The `run` command refuses files larger than {max_size} bytes at parse time (file is {size} bytes). Use a smaller script, or invoke large scripts with `nu path/to/script.nu`."
        )
    )]
    ScriptFileTooLarge {
        path: String,
        size: u64,
        max_size: u64,
        #[label("file too large for `run`: {path}")]
        span: Span,
    },

    #[error("Script file does not appear to be text")]
    #[diagnostic(
        code(nu::parser::script_file_not_text),
        help(
            "The `run` command only loads UTF-8 text scripts. Binary data (NUL bytes, invalid UTF-8, or dense control characters) is rejected."
        )
    )]
    ScriptFileNotText {
        path: String,
        #[label("not a text script for `run`: {path}")]
        span: Span,
    },

    #[error("File not found")]
    #[diagnostic(
        code(nu::parser::registered_file_not_found),
        help("registered files need to be available before your script is run")
    )]
    RegisteredFileNotFound(String, #[label("File not found: {0}")] Span),

    #[error("File not found")]
    #[diagnostic(code(nu::parser::file_not_found))]
    FileNotFound(String, #[label("File not found: {0}")] Span),

    #[error("Plugin not found")]
    #[diagnostic(
        code(nu::parser::plugin_not_found),
        help(
            "plugins need to be added to the plugin registry file before your script is run (see `plugin add`)"
        )
    )]
    PluginNotFound {
        name: String,
        #[label("Plugin not found: {name}")]
        name_span: Span,
        #[label("in this registry file")]
        plugin_config_span: Option<Span>,
    },

    #[error("Invalid literal")] // <problem> in <entity>.
    #[diagnostic()]
    InvalidLiteral(String, String, #[label("{0} in {1}")] Span),

    /// A filesize or duration literal is outside the 64-bit range of its type.
    ///
    /// - `0`: the type, `filesize` or `duration`
    #[error("Invalid literal")]
    #[diagnostic(code(nu::parser::literal_too_large))]
    LiteralTooLarge(String, #[label("{0} too large")] Span),

    /// The pattern of a destructuring `const` doesn't fit its value. This is the parse-time
    /// form of [`ShellError::PatternMismatch`](crate::ShellError::PatternMismatch).
    #[error("Pattern doesn't fit the value")]
    #[diagnostic(code(nu::parser::pattern_mismatch))]
    PatternMismatch {
        msg: String,
        #[label = "{msg}"]
        span: Span,
        #[help]
        help: Option<String>,
    },

    #[error("{0}")]
    #[diagnostic()]
    LabeledError(String, String, #[label("{1}")] Span),

    /// Evaluating an expression at parse time failed, as for a `const` value or the name given
    /// to `use`, `hide` or `source`. Made by [`ShellError::wrap`].
    ///
    /// - `report`: `error` rendered as a full report, with its own source snippet; this error's
    ///   message
    /// - `error`: the evaluation error itself, for places that show an error on one line, as the
    ///   REPL's status line does
    #[error("{report}")]
    #[diagnostic()]
    ParseTimeEval {
        report: String,
        error: Box<ShellError>,
        #[label("Encountered error during parse-time evaluation")]
        span: Span,
    },

    #[error("{error}")]
    #[diagnostic(help("{help}"))]
    LabeledErrorWithHelp {
        error: String,
        label: String,
        help: String,
        #[label("{label}")]
        span: Span,
    },

    #[error("Redirection can not be used with {0}.")]
    #[diagnostic()]
    RedirectingBuiltinCommand(
        &'static str,
        #[label("not allowed here")] Span,
        #[label("...and here")] Option<Span>,
    ),

    #[error("This command does not have a ...rest parameter")]
    #[diagnostic(
        code(nu::parser::unexpected_spread_arg),
        help(
            "To spread arguments, the command needs to define a multi-positional parameter in its signature, such as ...rest"
        )
    )]
    UnexpectedSpreadArg(String, #[label = "unexpected spread argument"] Span),

    /// Invalid assignment left-hand side
    ///
    /// ## Resolution
    ///
    /// Assignment requires that you assign to a mutable variable or cell path.
    #[error("Assignment to an immutable variable.")]
    #[diagnostic(
        code(nu::parser::assignment_requires_mutable_variable),
        help("declare the variable with `mut`, or shadow it again with `let`")
    )]
    AssignmentRequiresMutableVar(#[label("needs to be a mutable variable")] Span),

    /// Invalid assignment left-hand side
    ///
    /// ## Resolution
    ///
    /// Assignment requires that you assign to a variable or variable cell path.
    #[error("Assignment operations require a variable.")]
    #[diagnostic(
        code(nu::parser::assignment_requires_variable),
        help(
            "create a variable with `let`, `const` or `mut`, or put `$` before the name of an existing `mut` variable, as in `$x = 5`"
        )
    )]
    AssignmentRequiresVar(#[label("needs to be a variable")] Span),

    #[error("Attributes must be followed by a definition.")]
    #[diagnostic(
        code(nu::parser::attribute_requires_definition),
        help("try following this line with a `def` or `extern` definition")
    )]
    AttributeRequiresDefinition(#[label("must be followed by a definition")] Span),

    /// A signature is directly followed by a block without a space, like `def foo [param]{ }`.
    #[error("Missing space between the signature and the block.")]
    #[diagnostic(
        code(nu::parser::missing_space_before_block),
        help(
            "add a space after the closing delimiter of the signature: `def foo [param] {{ ... }}`"
        )
    )]
    MissingSpaceBeforeBlock(#[label("add a space before this block")] Span),
}

impl ParseError {
    /// Span covering the first `len` bytes of `span` (clamped to `span.end`).
    ///
    /// Used when labeling a multi-byte construct's opening delimiter.
    pub fn opener_span(span: Span, len: usize) -> Span {
        Span::new(span.start, span.start.saturating_add(len).min(span.end))
    }

    /// Build an [`Unclosed`](ParseError::Unclosed) with default help text.
    pub fn unclosed(
        delimiter: impl Into<Cow<'static, str>>,
        open_span: Span,
        end_span: Span,
    ) -> Self {
        Self::unclosed_with_hint(delimiter, open_span, end_span, None)
    }

    /// Build an [`Unclosed`](ParseError::Unclosed) with an optional structure hint
    /// (e.g. `record field ls`, `def foo`). Empty/`None` uses generic help.
    pub fn unclosed_with_hint(
        delimiter: impl Into<Cow<'static, str>>,
        open_span: Span,
        end_span: Span,
        structure_hint: Option<&str>,
    ) -> Self {
        let delimiter = delimiter.into();
        let help = default_unclosed_help(&delimiter, structure_hint);
        Self::Unclosed(delimiter, open_span, end_span, help)
    }

    /// Build an [`Unbalanced`](ParseError::Unbalanced) with default help text.
    pub fn unbalanced(open: &'static str, close: &'static str, close_span: Span) -> Self {
        Self::Unbalanced(
            open,
            close,
            close_span,
            default_unbalanced_help(open, close),
        )
    }

    /// The error to show where an error gets one line, as in the REPL status line or an editor
    /// diagnostic. It's this error, except for a [`ParseTimeEval`](ParseError::ParseTimeEval),
    /// whose message is a full multi-line report: that gives the evaluation error inside it.
    pub fn one_line_diagnostic(&self) -> &dyn Diagnostic {
        match self {
            ParseError::ParseTimeEval { error, .. } => error.as_ref(),
            error => error,
        }
    }

    /// [`one_line_diagnostic`](Self::one_line_diagnostic)'s headline and its first label on one
    /// line, as `Type mismatch: expected int, found string`. A label that only restates the
    /// headline, as `command doesn't support string input` does, is left out.
    pub fn headline_and_label(&self) -> String {
        let error = self.one_line_diagnostic();
        let headline = error.to_string();
        let headline = headline.trim_end_matches('.');
        let label = first_text_label(error)
            .and_then(|label| label.label().map(str::to_owned))
            .filter(|label| !restates(label, headline));
        match label {
            Some(label) => format!("{headline}: {label}"),
            None => headline.to_string(),
        }
    }

    /// The message for a tool that shows an error as one line of text, as an editor or a
    /// debugger does. It's this error's message, except for a
    /// [`ParseTimeEval`](ParseError::ParseTimeEval), whose message is a full report, and an
    /// [`InvalidVariableName`](ParseError::InvalidVariableName), whose headline is too short to
    /// say what is wrong: those give the [`headline_and_label`](Self::headline_and_label) instead,
    /// as `Incorrect value: Range must be bounded` or
    /// ``Invalid name: `-` is not allowed in a variable name``.
    pub fn one_line_message(&self) -> String {
        match self {
            ParseError::ParseTimeEval { .. } | ParseError::InvalidVariableName(..) => {
                self.headline_and_label()
            }
            error => error.to_string(),
        }
    }

    /// Where a tool points [`one_line_message`](Self::one_line_message). It's this error's span,
    /// except for a [`ParseTimeEval`](ParseError::ParseTimeEval): there it's the span of the label
    /// the message shows, as `into int` in `const d = ('abc' | into int)`, if that lies inside
    /// this error's span.
    pub fn one_line_span(&self) -> Span {
        let span = self.span();
        if let ParseError::ParseTimeEval { error, .. } = self
            && let Some(label) = first_text_label(error.as_ref())
        {
            let inner = Span::new(label.offset(), label.offset() + label.len());
            if !inner.is_empty() && span.contains_span(inner) {
                return inner;
            }
        }
        span
    }

    pub fn span(&self) -> Span {
        match self {
            ParseError::ExtraTokens(s) => *s,
            ParseError::ExtraPositional(_, s) => *s,
            ParseError::UnexpectedEof(_, s) => *s,
            // Jump-to-error: prefer where the closer was expected (mid-file or EOF).
            ParseError::Unclosed(_, _open, end, _) => *end,
            ParseError::Unbalanced(_, _, close, _) => *close,
            ParseError::Expected(_, s) => *s,
            ParseError::ExpectedWithStringMsg(_, s) => *s,
            ParseError::ExpectedWithDidYouMean(_, _, s) => *s,
            ParseError::Mismatch(_, _, s) => *s,
            ParseError::OperatorUnsupportedType { op_span, .. } => *op_span,
            ParseError::OperatorIncompatibleTypes { op_span, .. } => *op_span,
            ParseError::ExpectedKeyword(_, s) => *s,
            ParseError::UnexpectedKeyword(_, s) => *s,
            ParseError::ElseOnNewLine(s) => *s,
            ParseError::CantAliasKeyword(_, s) => *s,
            ParseError::CantAliasExpression(_, s) => *s,
            ParseError::BuiltinCommandInPipeline(_, s) => *s,
            ParseError::SourceInPipeline(s) => *s,
            ParseError::AssignInPipeline(_, _, _, s) => *s,
            ParseError::NameIsBuiltinVar(_, s) => *s,
            ParseError::NameIsKeyword(_, _, s) => *s,
            ParseError::CantHideKeyword(_, s) => *s,
            ParseError::CaptureOfMutableVar(s) => *s,
            ParseError::ColumnDefinedTwice(_, s, _) => *s,
            ParseError::IncorrectValue(_, s, _) => *s,
            ParseError::InvalidBinaryString(s, _) => *s,
            ParseError::MultipleRestParams(s) => *s,
            ParseError::VariableNotFound(_, s) => *s,
            ParseError::EnvVarNotVar(_, s) => *s,
            ParseError::VariableNotValid(s) => *s,
            ParseError::InvalidVariableName(s, _, _) => *s,
            ParseError::AliasNotValid(s) => *s,
            ParseError::CommandDefNotValid(s) => *s,
            ParseError::ModuleNotFound(s, _) => *s,
            ParseError::ModuleMissingModNuFile(_, s) => *s,
            ParseError::NamedAsModule(_, _, _, s) => *s,
            ParseError::ModuleDoubleMain(_, s) => *s,
            ParseError::ExportMainAliasNotAllowed(s) => *s,
            ParseError::CircularImport(_, s) => *s,
            ParseError::ActiveOverlayNotFound(s) => *s,
            ParseError::OverlayPrefixMismatch(_, _, s) => *s,
            ParseError::CantRemoveLastOverlay(s) => *s,
            ParseError::CantHideDefaultOverlay(_, s) => *s,
            ParseError::CantAddOverlayHelp(_, s) => *s,
            ParseError::DuplicateCommandDef(s) => *s,
            ParseError::UnknownCommand(s) => *s,
            ParseError::NonUtf8(s) => *s,
            ParseError::UnknownFlag(_, _, s, _) => *s,
            ParseError::RequiredAfterOptional(_, s) => *s,
            ParseError::PositionalAfterRest(_, s) => *s,
            ParseError::DuplicateParameter(_, s, _) => *s,
            ParseError::UnknownType(s) => *s,
            ParseError::TypeAliasUsedBeforeDefinition(_, s, _) => *s,
            ParseError::TypeAliasSelfReference(_, s) => *s,
            ParseError::ExternOnlySyntax { span: s, .. } => *s,
            ParseError::UnknownSourceColumn { span: s, .. } => *s,
            ParseError::JoinTypeMismatch { span: s, .. } => *s,
            ParseError::RouteFlagNotDeclared { span: s, .. } => *s,
            ParseError::UnboundProviderParameter { span: s, .. } => *s,
            ParseError::AdjacentParts(s) => *s,
            ParseError::InvalidSequence(_, s, _, _) => *s,
            ParseError::TypeAliasShadowsBuiltin(_, s) => *s,
            ParseError::TypeAliasNameNotValid(s) => *s,
            ParseError::TypeAliasWithParams(_, s) => *s,
            ParseError::TypeAliasMissingEquals { span: s, .. } => *s,
            ParseError::MissingFlagParam(_, s) => *s,
            ParseError::OnlyLastFlagInBatchCanTakeArg(s) => *s,
            ParseError::MissingPositional(_, s, _) => *s,
            ParseError::KeywordMissingArgument(_, _, s) => *s,
            ParseError::MissingType(s) => *s,
            ParseError::TypeMismatch(_, _, s) => *s,
            ParseError::TypeMismatchHelp(_, _, s, _) => *s,
            ParseError::InputMismatch(_, s) => *s,
            ParseError::OutputMismatch(_, _, s) => *s,
            ParseError::MissingRequiredFlag(_, s) => *s,
            ParseError::IncompleteMathExpression(s) => *s,
            ParseError::UnknownState(_, s) => *s,
            ParseError::InternalError(_, s) => *s,
            ParseError::IncompleteParser(s) => *s,
            ParseError::RestNeedsName(s) => *s,
            ParseError::ParameterMismatchType(_, _, _, s) => *s,
            ParseError::NonConstantDefaultValue(s) => *s,
            ParseError::ExtraColumns(_, s) => *s,
            ParseError::MissingColumns(_, s) => *s,
            ParseError::AssignmentMismatch(_, _, s) => *s,
            ParseError::WrongImportPattern(_, s) => *s,
            ParseError::ExportNotFound(s) => *s,
            ParseError::SourcedFileNotFound(_, s) => *s,
            ParseError::ScriptFileTooLarge { span, .. } => *span,
            ParseError::ScriptFileNotText { span, .. } => *span,
            ParseError::RegisteredFileNotFound(_, s) => *s,
            ParseError::FileNotFound(_, s) => *s,
            ParseError::PluginNotFound { name_span, .. } => *name_span,
            ParseError::LabeledError(_, _, s) => *s,
            ParseError::PatternMismatch { span, .. } => *span,
            ParseError::ParseTimeEval { span, .. } => *span,
            ParseError::ShellAndAnd(s) => *s,
            ParseError::ShellOrOr(s) => *s,
            ParseError::ShellErrRedirect(s) => *s,
            ParseError::ShellOutErrRedirect(s) => *s,
            ParseError::MultipleRedirections(_, _, s) => *s,
            ParseError::UnexpectedRedirection { span } => *span,
            ParseError::UnknownOperator(_, _, s) => *s,
            ParseError::InvalidLiteral(_, _, s) => *s,
            ParseError::LiteralTooLarge(_, s) => *s,
            ParseError::LabeledErrorWithHelp { span: s, .. } => *s,
            ParseError::RedirectingBuiltinCommand(_, s, _) => *s,
            ParseError::UnexpectedSpreadArg(_, s) => *s,
            ParseError::ExtraTokensAfterClosingDelimiter(s) => *s,
            ParseError::AssignmentRequiresVar(s) => *s,
            ParseError::AssignmentRequiresMutableVar(s) => *s,
            ParseError::AttributeRequiresDefinition(s) => *s,
            ParseError::MissingSpaceBeforeBlock(s) => *s,
            ParseError::KeywordShadowModuleMain(_, s) => *s,
            ParseError::NestingTooDeep(s) => *s,
        }
    }
}

fn default_unclosed_help(delimiter: &str, structure_hint: Option<&str>) -> String {
    match structure_hint {
        Some(hint) if !hint.is_empty() => format!(
            "Add a matching `{delimiter}` to close {hint}, or check that an earlier closer closed the wrong block."
        ),
        _ => format!(
            "Add a matching `{delimiter}` to close this delimiter, or check that an earlier closer closed the wrong block."
        ),
    }
}

/// The first label of `error` that has text: the one a one-line message shows.
fn first_text_label(error: &dyn Diagnostic) -> Option<LabeledSpan> {
    error.labels()?.find(|label| label.label().is_some())
}

/// Whether most of the words of `label` are already in `headline`.
fn restates(label: &str, headline: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        text.split_whitespace()
            .map(|word| {
                word.trim_matches(|c: char| c.is_ascii_punctuation())
                    .to_lowercase()
            })
            .filter(|word| !word.is_empty())
            .collect()
    };
    let headline = words(headline);
    let label = words(label);
    let shared = label.iter().filter(|word| headline.contains(word)).count();
    label.is_empty() || shared * 4 >= label.len() * 3
}

fn default_unbalanced_help(open: &str, close: &str) -> String {
    format!(
        "Remove this `{close}` if it is extra, or add a matching `{open}` earlier. If you closed a block too early, the real mistake may be above."
    )
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DidYouMean(Option<String>);

fn did_you_mean_impl(possibilities_bytes: &[&[u8]], input_bytes: &[u8]) -> Option<String> {
    let input = from_utf8(input_bytes).ok()?;
    let possibilities = possibilities_bytes
        .iter()
        .map(|p| from_utf8(p))
        .collect::<Result<Vec<&str>, Utf8Error>>()
        .ok()?;
    did_you_mean(&possibilities, input)
}
impl DidYouMean {
    pub fn new(possibilities_bytes: &[&[u8]], input_bytes: &[u8]) -> DidYouMean {
        DidYouMean(did_you_mean_impl(possibilities_bytes, input_bytes))
    }
}

impl From<Option<String>> for DidYouMean {
    fn from(value: Option<String>) -> Self {
        Self(value)
    }
}

impl Display for DidYouMean {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(suggestion) = &self.0 {
            write!(f, "Did you mean '{suggestion}'?")
        } else {
            write!(f, "")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ParseError, restates};
    use crate::Span;
    use rstest::rstest;

    #[test]
    fn one_line_message_of_invalid_name_includes_the_label() {
        let error = ParseError::InvalidVariableName(
            Span::new(4, 7),
            "`-` is not allowed in a variable name".into(),
            "Use a name such as `x`".into(),
        );
        assert_eq!(
            error.one_line_message(),
            "Invalid name: `-` is not allowed in a variable name"
        );
    }

    #[rstest]
    #[case(
        "command doesn't support string input",
        "Command does not support string input",
        true
    )]
    #[case("expected int, found string", "Type mismatch", false)]
    #[case("missing range", "Missing required positional argument", false)]
    fn restated_labels(#[case] label: &str, #[case] headline: &str, #[case] expected: bool) {
        assert_eq!(restates(label, headline), expected);
    }
}
