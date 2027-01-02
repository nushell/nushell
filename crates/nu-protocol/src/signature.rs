use crate::{
    BlockId, CompareTypes, DeclId, Delegation, DeprecationEntry, Example, FromValue, IntoValue,
    PipelineData, RefreshPolicy, ShellError, Span, SyntaxShape, TableRef, TableSource, Type,
    TypeSet, Value, VarId,
    engine::{Call, Command, CommandType, EngineState, Stack},
    shell_error::generic::GenericError,
};
use nu_utils::NuCow;
use serde::{Deserialize, Serialize};
use std::fmt::Write;

pub enum Parameter {
    Required(PositionalArg),
    Optional(PositionalArg),
    Rest(PositionalArg),
    Flag(Flag),
}

impl From<Flag> for Parameter {
    fn from(value: Flag) -> Self {
        Self::Flag(value)
    }
}

/// The signature definition of a named flag that either accepts a value or acts as a toggle flag
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Flag {
    pub long: String,
    pub short: Option<char>,
    pub arg: Option<SyntaxShape>,
    pub required: bool,
    pub desc: String,
    pub completion: Option<Completion>,

    // For custom commands
    pub var_id: Option<VarId>,
    pub default_value: Option<Value>,
}

impl Flag {
    /// The flag's long name, or `None` for a short-only flag (whose `long` is empty).
    #[inline]
    pub fn long_name(&self) -> Option<&str> {
        (!self.long.is_empty()).then_some(self.long.as_str())
    }

    /// Whether this flag's value type accepts `nothing`/`null`.
    ///
    /// Used so `--flag=$null` can either pass `null` through (when the type allows it) or omit
    /// the flag (when it does not). Switches (`arg: None`) never accept nothing — null means omit.
    #[inline]
    pub fn type_accepts_nothing(&self) -> bool {
        match &self.arg {
            Some(shape) => Type::Nothing.is_assignable_to(&shape.to_type()),
            None => false,
        }
    }

    #[inline]
    pub fn new(long: impl Into<String>) -> Self {
        Flag {
            long: long.into(),
            short: None,
            arg: None,
            required: false,
            desc: String::new(),
            completion: None,
            var_id: None,
            default_value: None,
        }
    }

    #[inline]
    pub fn short(self, short: char) -> Self {
        Self {
            short: Some(short),
            ..self
        }
    }

    #[inline]
    pub fn arg(self, arg: SyntaxShape) -> Self {
        Self {
            arg: Some(arg),
            ..self
        }
    }

    #[inline]
    pub fn required(self) -> Self {
        Self {
            required: true,
            ..self
        }
    }

    #[inline]
    pub fn desc(self, desc: impl Into<String>) -> Self {
        Self {
            desc: desc.into(),
            ..self
        }
    }

    #[inline]
    pub fn completion(self, completion: Completion) -> Self {
        Self {
            completion: Some(completion),
            ..self
        }
    }
}

/// The signature definition for a positional argument
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PositionalArg {
    pub name: String,
    pub desc: String,
    pub shape: SyntaxShape,
    pub completion: Option<Completion>,

    // For custom commands
    pub var_id: Option<VarId>,
    pub default_value: Option<Value>,
}

impl PositionalArg {
    #[inline]
    pub fn new(name: impl Into<String>, shape: SyntaxShape) -> Self {
        Self {
            name: name.into(),
            desc: String::new(),
            shape,
            completion: None,
            var_id: None,
            default_value: None,
        }
    }

    #[inline]
    pub fn desc(self, desc: impl Into<String>) -> Self {
        Self {
            desc: desc.into(),
            ..self
        }
    }

    #[inline]
    pub fn completion(self, completion: Completion) -> Self {
        Self {
            completion: Some(completion),
            ..self
        }
    }

    #[inline]
    pub fn required(self) -> Parameter {
        Parameter::Required(self)
    }

    #[inline]
    pub fn optional(self) -> Parameter {
        Parameter::Optional(self)
    }

    #[inline]
    pub fn rest(self) -> Parameter {
        Parameter::Rest(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandWideCompleter {
    External,
    Command(DeclId),
}

/// A built-in completion a command declares for one of its arguments, dispatched on by the
/// completer so renaming the command can't silently disable its argument completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuiltinCompletion {
    /// A `.nu` file or directory (`use`, `overlay use`, `source-env`).
    NuFile(NuFile),
    /// The exported members of an already-named module (`use spam <tab>`).
    ModuleExports,
    /// An environment variable name (`hide-env`).
    EnvVar,
    /// An active overlay name (`overlay hide`).
    Overlay,
    /// A command name.
    Command(CommandNames),
    /// A column of the table or record piped into the command (`move`, `uniq-by`).
    Column,
    /// The id of a running process, found by its name too (`kill`).
    Process,
    /// A filesystem path.
    Path(PathArg),
}

/// What a `.nu` file argument names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NuFile {
    /// A module, which may be found by name or be one of the virtual `std/` modules (`use`,
    /// `overlay use`).
    Module,
    /// A script that must exist, since it is read when the call is parsed (`source-env`).
    Script,
}

/// Which commands a command-name argument names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandNames {
    /// Any command, a program on the `PATH` too (`which`).
    All,
    /// A command of the shell, whose later rest arguments name its subcommands (`help`,
    /// `attr complete`).
    Internal,
}

/// What a command needs of a path argument: what completion offers for it, and whether it must
/// exist for the command to work, which lets a history hint skip a line naming a missing path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PathArg {
    /// Any file or directory, which need not exist yet (`start`, `path relative-to`).
    Any,
    /// A file or directory that exists (`open`, `ls`, `rm`).
    Existing,
    /// A directory that exists; completion offers directories only (`cd`).
    Directory,
    /// Files or directories that exist, then a last argument of the rest parameter that names a
    /// destination, which need not (`cp`, `mv`).
    SourcesThenTarget,
}

impl PathArg {
    /// Whether completion offers directories only.
    pub fn directories(self) -> bool {
        self == Self::Directory
    }
}

impl BuiltinCompletion {
    /// What this completion needs to exist of its argument's path, when it needs it to exist.
    pub fn required_path(&self) -> Option<PathArg> {
        match *self {
            Self::Path(PathArg::Any) => None,
            Self::Path(arg) => Some(arg),
            Self::NuFile(NuFile::Script) => Some(PathArg::Existing),
            _ => None,
        }
    }
}

/// Where the completions of a parameter, flag or hole come from: what is written after `@` in
/// `TYPE@SOURCE`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Completion {
    /// A custom completer command: `@my-completer`.
    Command(DeclId),
    /// A fixed list of words: `@[a b]`.
    List(NuCow<&'static [&'static str], Vec<String>>),
    /// A completion the engine provides for the argument (module/env/command names, …).
    Builtin(BuiltinCompletion),
    /// Rows of a table, offering one of its columns: `@git-refs.name(kind: branch)`,
    /// `@$tbl.col`, `@hosts`. Written in an `extern` or a `type`.
    Table(Box<TableSource>),
    /// A value that is itself a command line, a remote world or shell code: `@command`,
    /// `@(argv-of ld --split ",")`. Written in an `extern` or a `type`.
    Delegation(Delegation),
}

impl Completion {
    pub const fn new_list(list: &'static [&'static str]) -> Self {
        Self::List(NuCow::Borrowed(list))
    }

    /// Paths, as `arg` needs them.
    pub const fn path(arg: PathArg) -> Self {
        Self::Builtin(BuiltinCompletion::Path(arg))
    }

    /// `.nu` files, as `file` names them.
    pub const fn nu_file(file: NuFile) -> Self {
        Self::Builtin(BuiltinCompletion::NuFile(file))
    }

    /// Command names, of `names`.
    pub const fn commands(names: CommandNames) -> Self {
        Self::Builtin(BuiltinCompletion::Command(names))
    }

    pub fn to_value(&self, engine_state: &EngineState, span: Span) -> Value {
        match self {
            Completion::Command(id) => engine_state
                .get_decl(*id)
                .name()
                .to_owned()
                .into_value(span),
            // No list to surface; name it so `scope commands` stays honest.
            Completion::Builtin(kind) => Value::string(
                match kind {
                    BuiltinCompletion::NuFile(_) => "<nu-file>",
                    BuiltinCompletion::ModuleExports => "<module-exports>",
                    BuiltinCompletion::EnvVar => "<env-var>",
                    BuiltinCompletion::Overlay => "<overlay-name>",
                    BuiltinCompletion::Command(_) => "<command-name>",
                    BuiltinCompletion::Column => "<column>",
                    BuiltinCompletion::Process => "<process>",
                    BuiltinCompletion::Path(PathArg::Directory) => "<directory>",
                    BuiltinCompletion::Path(_) => "<path>",
                },
                span,
            ),
            Completion::Table(table) => {
                let source = match &table.table {
                    TableRef::Provider(id) => engine_state.get_decl(*id).name().to_owned(),
                    TableRef::Const(_) => "<const>".to_owned(),
                    TableRef::Builtin(builtin) => builtin.name().to_owned(),
                };
                match &table.column {
                    Some(column) => Value::string(format!("{source}.{}", column.item), span),
                    None => Value::string(source, span),
                }
            }
            Completion::Delegation(delegation) => Value::string(
                match delegation {
                    Delegation::Command { .. } => "<command>",
                    Delegation::ArgvOf { .. } => "<argv-of>",
                    Delegation::Script { .. } => "<script>",
                    Delegation::Remote { .. } => "<remote>",
                },
                span,
            ),
            Completion::List(list) => match list {
                NuCow::Borrowed(list) => list
                    .iter()
                    .map(|&e| e.into_value(span))
                    .collect::<Vec<Value>>()
                    .into_value(span),
                NuCow::Owned(list) => list
                    .iter()
                    .cloned()
                    .map(|e| e.into_value(span))
                    .collect::<Vec<Value>>()
                    .into_value(span),
            },
        }
    }
}

/// Command categories
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Category {
    Bits,
    Bytes,
    Chart,
    Conversions,
    Core,
    Custom(String),
    Database,
    Date,
    Debug,
    Default,
    Deprecated,
    Removed,
    Env,
    Experimental,
    FileSystem,
    Filters,
    Formats,
    Generators,
    Hash,
    History,
    Math,
    Misc,
    Network,
    Path,
    Platform,
    Plugin,
    Random,
    Shells,
    Strings,
    System,
    Viewers,
}

impl std::fmt::Display for Category {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let msg = match self {
            Category::Bits => "bits",
            Category::Bytes => "bytes",
            Category::Chart => "chart",
            Category::Conversions => "conversions",
            Category::Core => "core",
            Category::Custom(name) => name,
            Category::Database => "database",
            Category::Date => "date",
            Category::Debug => "debug",
            Category::Default => "default",
            Category::Deprecated => "deprecated",
            Category::Removed => "removed",
            Category::Env => "env",
            Category::Experimental => "experimental",
            Category::FileSystem => "filesystem",
            Category::Filters => "filters",
            Category::Formats => "formats",
            Category::Generators => "generators",
            Category::Hash => "hash",
            Category::History => "history",
            Category::Math => "math",
            Category::Misc => "misc",
            Category::Network => "network",
            Category::Path => "path",
            Category::Platform => "platform",
            Category::Plugin => "plugin",
            Category::Random => "random",
            Category::Shells => "shells",
            Category::Strings => "strings",
            Category::System => "system",
            Category::Viewers => "viewers",
        };

        write!(f, "{msg}")
    }
}

pub fn category_from_string(category: &str) -> Category {
    match category {
        "bits" => Category::Bits,
        "bytes" => Category::Bytes,
        "chart" => Category::Chart,
        "conversions" => Category::Conversions,
        // Let's protect our own "core" commands by preventing scripts from having this category.
        "core" => Category::Custom("custom_core".to_string()),
        "database" => Category::Database,
        "date" => Category::Date,
        "debug" => Category::Debug,
        "default" => Category::Default,
        "deprecated" => Category::Deprecated,
        "removed" => Category::Removed,
        "env" => Category::Env,
        "experimental" => Category::Experimental,
        "filesystem" => Category::FileSystem,
        "filter" => Category::Filters,
        "formats" => Category::Formats,
        "generators" => Category::Generators,
        "hash" => Category::Hash,
        "history" => Category::History,
        "math" => Category::Math,
        "misc" => Category::Misc,
        "network" => Category::Network,
        "path" => Category::Path,
        "platform" => Category::Platform,
        "plugin" => Category::Plugin,
        "random" => Category::Random,
        "shells" => Category::Shells,
        "strings" => Category::Strings,
        "system" => Category::System,
        "viewers" => Category::Viewers,
        _ => Category::Custom(category.to_string()),
    }
}

/// How the type a command gives follows from the type it is piped, where `input_output_types` can
/// only say `table` or `any`.
///
/// Completion types a pipeline by it and nothing is rejected for it. `Flow` in `nu-parser` reads
/// it, and gives up where the input or the arguments don't tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Follows {
    /// It doesn't: `input_output_types` says all there is.
    #[default]
    Declared,
    /// The input's own type (`where`, `sort-by`, `take`), for an input that `input_output_types`
    /// gives back as it is. A range that comes out as a list, or a record as a table, doesn't.
    Input,
    /// The items of a list or the rows of a table, fewer perhaps (`find`, `compact`), unless
    /// `--only-matching` takes parts of them. Any other input comes out as `input_output_types`
    /// says: a record loses columns, a string is split.
    Items,
    /// One row of the input, or with a count some of them (`first`, `last`).
    Row,
    /// The columns the arguments name (`select`).
    Select,
    /// All but the columns the arguments name (`reject`).
    Reject,
    /// What is at the cell path (`get`).
    Get,
    /// The input under new column names (`rename`).
    Rename,
    /// The input with the second argument at the cell path (`insert`, `update`, `upsert`).
    Set,
    /// The input with the columns after the first argument there in every row (`default`).
    Fill,
    /// The rows as `item`, each beside its `index` (`enumerate`).
    Enumerate,
    /// The columns of the input and those of the first argument, whose value one in both has
    /// (`merge`).
    Merge,
    /// As [`Merge`](Self::Merge), and a record in both is merged in its turn (`merge deep`).
    MergeDeep,
    /// The columns of the input and those of the first argument, but for a key they share, each
    /// between `--prefix` and `--suffix` and with a `_` after it for as long as its name is
    /// taken (`join`). With `--anti`, the input's alone.
    Join,
}

/// A column of the table or record a command gives, see [`Signature::columns`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputColumn {
    pub name: String,
    pub ty: Type,
    /// The long name of the switch that adds the column. `None` for one that is always there.
    pub flag: Option<String>,
    /// The words the column usually holds, where they are few. See [`Signature::column_values`].
    #[serde(default)]
    pub values: Vec<String>,
}

/// Signature information of a [`Command`]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Signature {
    pub name: String,
    pub description: String,
    pub extra_description: String,
    pub search_terms: Vec<String>,
    pub required_positional: Vec<PositionalArg>,
    pub optional_positional: Vec<PositionalArg>,
    pub rest_positional: Option<PositionalArg>,
    pub named: Vec<Flag>,
    pub input_output_types: Vec<(Type, Type)>,
    pub allow_variants_without_examples: bool,
    pub is_filter: bool,
    pub creates_scope: bool,
    pub allows_unknown_args: bool,
    /// Set by `extern --strict`: a flag the signature doesn't declare is a parse error, even
    /// though `allows_unknown_args` still passes `--` and other arguments through.
    #[serde(default)]
    pub rejects_unknown_flags: bool,
    pub complete: Option<CommandWideCompleter>,
    // Signature category used to classify commands stored in the list of declarations
    pub category: Category,
    /// How the output type follows from the input type.
    #[serde(default)]
    pub follows: Follows,
    /// Whether a closure argument runs once per row or item of the input, which is its first
    /// parameter.
    #[serde(default)]
    pub hands_rows: bool,
    /// The columns of the output table or record, for a command whose switches or build decide
    /// which there are. `input_output_types` holds for every call, so it says `table` there.
    #[serde(default)]
    pub columns: Vec<OutputColumn>,
}

impl PartialEq for Signature {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.description == other.description
            && self.required_positional == other.required_positional
            && self.optional_positional == other.optional_positional
            && self.rest_positional == other.rest_positional
            && self.is_filter == other.is_filter
    }
}

impl Eq for Signature {}

fn type_involves_custom(ty: &Type) -> bool {
    match ty {
        Type::Custom(_) => true,
        Type::OneOf(types) => types.iter().any(type_involves_custom),
        Type::List(inner) => type_involves_custom(inner),
        _ => false,
    }
}

fn is_structured_type(ty: &Type) -> bool {
    matches!(ty, Type::List(_) | Type::Table(_) | Type::Record(_))
}

/// Custom values are assignable to list/table/record so `get` / `into record` type-check.
/// That special case must not steal the output type of a real custom IO pair
/// (`semver | into string` is a string, not `oneof<list, table, record>`).
///
/// A union input is checked one member at a time. The pair is a fallback only when every member
/// that is assignable to `declared` gets there through that special case. Comparing the whole
/// union drops real pairs, such as the `list<any>` pair of `update` for
/// `oneof<list<int>, matrix>` input. Callers check that `input` is assignable to `declared`
/// first, so at least one member is.
fn is_custom_structured_fallback(input: &Type, declared: &Type) -> bool {
    if !type_involves_custom(input) || !is_structured_type(declared) {
        return false;
    }
    match input {
        Type::OneOf(types) => types
            .iter()
            .filter(|ty| ty.is_assignable_to(declared))
            .all(|ty| is_custom_structured_fallback(ty, declared)),
        _ => input.compare_types(declared).is_none(),
    }
}

impl Signature {
    /// Creates a new signature for a command with `name`
    pub fn new(name: impl Into<String>) -> Signature {
        Signature {
            name: name.into(),
            description: String::new(),
            extra_description: String::new(),
            search_terms: vec![],
            required_positional: vec![],
            optional_positional: vec![],
            rest_positional: None,
            input_output_types: vec![],
            allow_variants_without_examples: false,
            named: vec![],
            is_filter: false,
            creates_scope: false,
            category: Category::Default,
            allows_unknown_args: false,
            rejects_unknown_flags: false,
            complete: None,
            follows: Follows::Declared,
            hands_rows: false,
            columns: vec![],
        }
    }

    /// Declare how the output type follows from the input type.
    pub fn follows(mut self, follows: Follows) -> Signature {
        self.follows = follows;
        self
    }

    /// Declare that a closure argument runs once per row of the input.
    pub fn hands_rows(mut self) -> Signature {
        self.hands_rows = true;
        self
    }

    /// Declare columns of the output table or record: those that are always there, or with `flag`
    /// those that switch adds.
    pub fn columns<'a>(
        mut self,
        flag: Option<&str>,
        columns: impl IntoIterator<Item = (&'a str, Type)>,
    ) -> Signature {
        let columns = columns.into_iter();
        self.columns.extend(columns.map(|(name, ty)| OutputColumn {
            name: name.into(),
            ty,
            flag: flag.map(Into::into),
            values: Vec::new(),
        }));
        self
    }

    /// Declare the words that `column`, declared with [`Self::columns`], usually holds, the most
    /// common first. They are what completion offers to compare it with; it may hold others.
    pub fn column_values(mut self, column: &str, values: &[&str]) -> Signature {
        let declared = self.columns.iter_mut().find(|c| c.name == column);
        debug_assert!(declared.is_some(), "`{}` has no `{column}`", self.name);
        if let Some(declared) = declared {
            declared.values = values.iter().map(ToString::to_string).collect();
        }
        self
    }

    /// Look up a flag by [`crate::ast::FlagRef`].
    pub fn flag(&self, r: crate::ast::FlagRef<'_>) -> Option<&Flag> {
        match r {
            crate::ast::FlagRef::Long(name) => {
                (!name.is_empty()).then(|| self.named.iter().find(|f| f.long == name))?
            }
            crate::ast::FlagRef::Short(s) => {
                let ch = s.chars().next()?;
                self.named.iter().find(|f| f.short == Some(ch))
            }
        }
    }

    /// Gets the input type from the signature
    ///
    /// - If the input was unspecified  [`Type::Any`] is returned.
    /// - If the signature has a single input type, it is returned.
    /// - If there are multiple input types, a [union](Type::union) of them is returned.
    pub fn get_input_type(&self) -> Type {
        match self.input_output_types.as_slice() {
            [] => Type::Any,
            [(input, _output)] => input.clone(),
            multiple => Type::one_of(multiple.iter().map(|(input, _)| input.clone())),
        }
    }

    /// Gets the output type from the signature based on `input`
    ///
    /// - If the signature's output was unspecified [`Type::Any`] is returned.
    /// - If `input` is [`None`], it's treated as [`Type::Any`]. i.e. all IO pairs are considered.
    /// - IO pairs where the given `input` is [assignable to](crate::CompareTypes::is_assignable_to)
    ///   the input type are considered valid.
    /// - Custom values are assignable to list/table/record. Those fallback pairs are ignored
    ///   when a lattice match exists (so `semver | into string` is `string`).
    /// - [Union](TypeSet::union) of remaining outputs is returned.
    /// - When no pair takes a `range` input, the pairs that take it as a list of numbers are
    ///   used (see [`Type::takes_range_as_list`]).
    /// - If there are no valid IO pairs for the given `input`, [`None`] is returned.
    // XXX: remove?
    pub fn get_output_type(&self, input_type: Option<&Type>) -> Option<Type> {
        if self.input_output_types.is_empty() {
            return Some(Type::Any);
        }
        let input = input_type.unwrap_or(&Type::Any);
        self.declared_output_type(input).or_else(|| {
            // A range goes as a list of numbers to a command that takes one but no range.
            let has_range = match input {
                Type::Range => true,
                Type::OneOf(types) => types.iter().any(|ty| *ty == Type::Range),
                _ => false,
            };
            if !has_range {
                return None;
            }
            self.input_output_types
                .iter()
                .filter(|(in_ty, _)| in_ty.takes_range_as_list())
                .map(|(_, out)| out.clone())
                .reduce(Type::union)
        })
    }

    /// Whether a range sent to this command arrives as the stream of numbers it counts through:
    /// the command takes a list of numbers (see [`Type::takes_range_as_list`]) and no input type
    /// it has fits a range as it is.
    pub fn takes_range_as_list(&self) -> bool {
        let inputs = || self.input_output_types.iter().map(|(input, _)| input);
        inputs().any(Type::takes_range_as_list) && !inputs().any(Type::holds_range)
    }

    /// The output type of the entries whose input type accepts `input`, as
    /// [`Signature::get_output_type`] gives it before it counts a range as a list.
    fn declared_output_type(&self, input: &Type) -> Option<Type> {
        // Entries whose input type accepts `input` are the candidates; among those, the ones
        // that are not merely a structured-type fallback for a custom value are preferred. Two
        // passes without temporary collections: this runs for every call the parser
        // type-checks.
        let mut any_match = false;
        let mut any_strict_match = false;
        for (in_ty, _) in &self.input_output_types {
            if input.is_assignable_to(in_ty) {
                any_match = true;
                if !is_custom_structured_fallback(input, in_ty) {
                    any_strict_match = true;
                    break;
                }
            }
        }
        if !any_match {
            return None;
        }

        self.input_output_types
            .iter()
            .filter(|(in_ty, _)| {
                input.is_assignable_to(in_ty)
                    && (!any_strict_match || !is_custom_structured_fallback(input, in_ty))
            })
            .map(|(_, out)| out.clone())
            .reduce(Type::union)
    }

    /// Add a default help option to a signature
    pub fn add_help(mut self) -> Signature {
        // default help flag
        let flag = Flag {
            long: "help".into(),
            short: Some('h'),
            arg: None,
            desc: "Display the help message for this command".into(),
            required: false,
            var_id: None,
            default_value: None,
            completion: None,
        };
        self.named.push(flag);
        self
    }

    /// Build an internal signature with default help option
    ///
    /// This is equivalent to `Signature::new(name).add_help()`.
    pub fn build(name: impl Into<String>) -> Signature {
        Signature::new(name.into()).add_help()
    }

    /// Add a description to the signature
    ///
    /// This should be a single sentence as it is the part shown for example in the completion
    /// menu.
    pub fn description(mut self, msg: impl Into<String>) -> Signature {
        self.description = msg.into();
        self
    }

    /// Add an extra description to the signature.
    ///
    /// Here additional documentation can be added
    pub fn extra_description(mut self, msg: impl Into<String>) -> Signature {
        self.extra_description = msg.into();
        self
    }

    /// Add search terms to the signature
    pub fn search_terms(mut self, terms: Vec<String>) -> Signature {
        self.search_terms = terms;
        self
    }

    /// Update signature's fields from a Command trait implementation
    pub fn update_from_command(mut self, command: &dyn Command) -> Signature {
        self.search_terms = command
            .search_terms()
            .into_iter()
            .map(|term| term.to_string())
            .collect();
        self.extra_description = command.extra_description().to_string();
        self.description = command.description().to_string();
        self
    }

    /// Allow unknown signature parameters
    pub fn allows_unknown_args(mut self) -> Signature {
        self.allows_unknown_args = true;
        self
    }

    pub fn param(mut self, param: impl Into<Parameter>) -> Self {
        let param: Parameter = param.into();
        match param {
            Parameter::Flag(flag) => {
                if let Some(s) = flag.short {
                    assert!(
                        !self.get_shorts().contains(&s),
                        "There may be duplicate short flags for '-{s}'"
                    );
                }

                let name = flag.long.as_str();
                assert!(
                    !self.get_names().contains(&name),
                    "There may be duplicate name flags for '--{name}'"
                );

                self.named.push(flag);
            }
            Parameter::Required(positional_arg) => {
                self.required_positional.push(positional_arg);
            }
            Parameter::Optional(positional_arg) => {
                self.optional_positional.push(positional_arg);
            }
            Parameter::Rest(positional_arg) => {
                assert!(
                    self.rest_positional.is_none(),
                    "Tried to set rest arguments more than once"
                );
                self.rest_positional = Some(positional_arg);
            }
        }
        self
    }

    /// Add a required positional argument to the signature
    pub fn required(
        mut self,
        name: impl Into<String>,
        shape: impl Into<SyntaxShape>,
        desc: impl Into<String>,
    ) -> Signature {
        self.required_positional.push(PositionalArg {
            name: name.into(),
            desc: desc.into(),
            shape: shape.into(),
            var_id: None,
            default_value: None,
            completion: None,
        });

        self
    }

    /// Add an optional positional argument to the signature
    pub fn optional(
        mut self,
        name: impl Into<String>,
        shape: impl Into<SyntaxShape>,
        desc: impl Into<String>,
    ) -> Signature {
        self.optional_positional.push(PositionalArg {
            name: name.into(),
            desc: desc.into(),
            shape: shape.into(),
            var_id: None,
            default_value: None,
            completion: None,
        });

        self
    }

    /// Add a rest positional parameter
    ///
    /// Rest positionals (also called [rest parameters][rp]) are treated as
    /// optional: passing 0 arguments is a valid call.  If the command requires
    /// at least one argument, it must be checked by the implementation.
    ///
    /// [rp]: https://www.nushell.sh/book/custom_commands.html#rest-parameters
    pub fn rest(
        mut self,
        name: &str,
        shape: impl Into<SyntaxShape>,
        desc: impl Into<String>,
    ) -> Signature {
        self.rest_positional = Some(PositionalArg {
            name: name.into(),
            desc: desc.into(),
            shape: shape.into(),
            var_id: None,
            default_value: None,
            completion: None,
        });

        self
    }

    /// Is this command capable of operating on its input via cell paths?
    pub fn operates_on_cell_paths(&self) -> bool {
        self.required_positional
            .iter()
            .chain(self.rest_positional.iter())
            .any(|pos| {
                matches!(
                    pos,
                    PositionalArg {
                        shape: SyntaxShape::CellPath,
                        ..
                    }
                )
            })
    }

    /// Add an optional named flag argument to the signature
    pub fn named(
        mut self,
        name: impl Into<String>,
        shape: impl Into<SyntaxShape>,
        desc: impl Into<String>,
        short: Option<char>,
    ) -> Signature {
        let (name, s) = self.check_names(name, short);

        self.named.push(Flag {
            long: name,
            short: s,
            arg: Some(shape.into()),
            required: false,
            desc: desc.into(),
            var_id: None,
            default_value: None,
            completion: None,
        });

        self
    }

    /// Add a required named flag argument to the signature
    pub fn required_named(
        mut self,
        name: impl Into<String>,
        shape: impl Into<SyntaxShape>,
        desc: impl Into<String>,
        short: Option<char>,
    ) -> Signature {
        let (name, s) = self.check_names(name, short);

        self.named.push(Flag {
            long: name,
            short: s,
            arg: Some(shape.into()),
            required: true,
            desc: desc.into(),
            var_id: None,
            default_value: None,
            completion: None,
        });

        self
    }

    /// Add a switch to the signature
    pub fn switch(
        mut self,
        name: impl Into<String>,
        desc: impl Into<String>,
        short: Option<char>,
    ) -> Signature {
        let (name, s) = self.check_names(name, short);

        self.named.push(Flag {
            long: name,
            short: s,
            arg: None,
            required: false,
            desc: desc.into(),
            var_id: None,
            default_value: None,
            completion: None,
        });

        self
    }

    /// Changes the input type of the command signature
    pub fn input_output_type(mut self, input_type: Type, output_type: Type) -> Signature {
        self.input_output_types.push((input_type, output_type));
        self
    }

    /// Set the input-output type signature variants of the command
    pub fn input_output_types(mut self, input_output_types: Vec<(Type, Type)>) -> Signature {
        self.input_output_types = input_output_types;
        self
    }

    /// Changes the signature category
    pub fn category(mut self, category: Category) -> Signature {
        self.category = category;

        self
    }

    /// Sets that signature will create a scope as it parses
    pub fn creates_scope(mut self) -> Signature {
        self.creates_scope = true;
        self
    }

    // Is it allowed for the type signature to feature a variant that has no corresponding example?
    pub fn allow_variants_without_examples(mut self, allow: bool) -> Signature {
        self.allow_variants_without_examples = allow;
        self
    }

    /// Show each optional keyword with its own argument in help and LSP output.
    /// The parser needs all the alternatives because, for example, `finally`
    /// can appear with or without `catch` in `try`.
    pub fn for_help(mut self, command_type: CommandType) -> Self {
        if command_type == CommandType::Keyword {
            for positional in &mut self.optional_positional {
                if let SyntaxShape::OneOf(choices) = &positional.shape
                    && let Some(choice) = choices.iter().find(|choice| {
                        matches!(choice, SyntaxShape::Keyword(kw, _) if kw == positional.name.as_bytes())
                    })
                {
                    positional.shape = choice.clone();
                }
            }
        }
        self
    }

    /// A string rendering of the command signature
    ///
    /// If the command has flags, all of them will be shown together as
    /// `{flags}`.
    pub fn call_signature(&self) -> String {
        let mut one_liner = String::new();
        one_liner.push_str(&self.name);
        one_liner.push(' ');

        // Note: the call signature needs flags first because on the nu commandline,
        // flags will precede the script file name. Flags for internal commands can come
        // either before or after (or around) positional parameters, so there isn't a strong
        // preference, so we default to the more constrained example.
        if self.named.len() > 1 {
            one_liner.push_str("{flags} ");
        }

        for positional in &self.required_positional {
            one_liner.push_str(&get_positional_short_name(positional, true));
        }
        for positional in &self.optional_positional {
            one_liner.push_str(&get_positional_short_name(positional, false));
        }

        if let Some(rest) = &self.rest_positional {
            let _ = write!(one_liner, "...{}", get_positional_short_name(rest, false));
        }

        // if !self.subcommands.is_empty() {
        //     one_liner.push_str("<subcommand> ");
        // }

        one_liner
    }

    /// Get list of the short-hand flags
    pub fn get_shorts(&self) -> Vec<char> {
        self.named.iter().filter_map(|f| f.short).collect()
    }

    /// Get list of the long-hand flags
    pub fn get_names(&self) -> Vec<&str> {
        self.named.iter().map(|f| f.long.as_str()).collect()
    }

    /// Checks if short or long options are already present
    ///
    /// ## Panics
    ///
    /// Panics if one of them is found.
    // XXX: return result instead of a panic
    fn check_names(&self, name: impl Into<String>, short: Option<char>) -> (String, Option<char>) {
        let s = short.inspect(|c| {
            assert!(
                !self.get_shorts().contains(c),
                "There may be duplicate short flags for '-{c}'"
            );
        });

        let name = {
            let name: String = name.into();
            assert!(
                !self.get_names().contains(&name.as_str()),
                "There may be duplicate name flags for '--{name}'"
            );
            name
        };

        (name, s)
    }

    /// Returns an argument with the index `position`
    ///
    /// It will index, in order, required arguments, then optional, then the
    /// trailing `...rest` argument. Note that the `...rest` argument must be
    /// a [`Value::List`], therefore this method may not work as intended when
    /// the closure uses a rest argument.
    pub fn get_positional(&self, position: usize) -> Option<&PositionalArg> {
        if position < self.required_positional.len() {
            self.required_positional.get(position)
        } else if position < (self.required_positional.len() + self.optional_positional.len()) {
            self.optional_positional
                .get(position - self.required_positional.len())
        } else {
            self.rest_positional.as_ref()
        }
    }

    /// Returns the number of (optional) positional parameters in a signature
    ///
    /// This does _not_ include the `...rest` parameter, even if it's present.
    pub fn num_positionals(&self) -> usize {
        let mut total = self.required_positional.len() + self.optional_positional.len();

        for positional in &self.required_positional {
            if let SyntaxShape::Keyword(..) = positional.shape {
                // Keywords have a required argument, so account for that
                total += 1;
            }
        }
        for positional in &self.optional_positional {
            if let SyntaxShape::Keyword(..) = positional.shape {
                // Keywords have a required argument, so account for that
                total += 1;
            }
        }
        total
    }

    /// Find the matching long flag
    pub fn get_long_flag(&self, name: &str) -> Option<Flag> {
        if name.is_empty() {
            return None;
        }
        for flag in &self.named {
            if flag.long == name {
                return Some(flag.clone());
            }
        }
        None
    }

    /// Find the matching long flag
    pub fn get_short_flag(&self, short: char) -> Option<Flag> {
        for flag in &self.named {
            if let Some(short_flag) = &flag.short
                && *short_flag == short
            {
                return Some(flag.clone());
            }
        }
        None
    }

    /// Set the filter flag for the signature
    pub fn filter(mut self) -> Signature {
        self.is_filter = true;
        self
    }

    /// Create a placeholder implementation of Command as a way to predeclare a definition's
    /// signature so other definitions can see it. This placeholder is later replaced with the
    /// full definition in a second pass of the parser.
    pub fn predeclare(self) -> Box<dyn Command> {
        self.predeclare_with_command_type(CommandType::Builtin, false)
    }

    /// Create a placeholder implementation of Command as a way to predeclare a definition's
    /// signature with an explicit command type. `redirect_env` records a `--env` flag seen on
    /// the definition, which cannot be read from a block until the body is parsed.
    pub fn predeclare_with_command_type(
        self,
        command_type: CommandType,
        redirect_env: bool,
    ) -> Box<dyn Command> {
        Box::new(Predeclaration {
            signature: self,
            command_type,
            redirect_env,
        })
    }

    /// Combines a signature and a block into a runnable block
    pub fn into_block_command(
        self,
        block_id: BlockId,
        attributes: Vec<(String, Value)>,
        examples: Vec<CustomExample>,
        refresh: Option<RefreshPolicy>,
    ) -> Box<dyn Command> {
        Box::new(BlockCommand {
            signature: self,
            block_id,
            attributes,
            examples,
            refresh,
        })
    }
}

#[derive(Clone)]
struct Predeclaration {
    signature: Signature,
    command_type: CommandType,
    redirect_env: bool,
}

impl Command for Predeclaration {
    fn name(&self) -> &str {
        &self.signature.name
    }

    fn signature(&self) -> Signature {
        self.signature.clone()
    }

    fn description(&self) -> &str {
        &self.signature.description
    }

    fn extra_description(&self) -> &str {
        &self.signature.extra_description
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, crate::ShellError> {
        // A call can only resolve to a predeclaration whose `def` never defined it; report that
        // instead of panicking on the user's input.
        Err(crate::ShellError::NushellFailedSpanned {
            msg: "Can't run a predeclaration without a body".to_string(),
            label: "originates from here".to_string(),
            span: call.head,
        })
    }

    fn command_type(&self) -> CommandType {
        self.command_type
    }

    fn redirects_env(&self) -> bool {
        self.redirect_env
    }
}

fn get_positional_short_name(arg: &PositionalArg, is_required: bool) -> String {
    match &arg.shape {
        SyntaxShape::Keyword(name, ..) => {
            if is_required {
                format!("{} <{}> ", String::from_utf8_lossy(name), arg.name)
            } else {
                format!("({} <{}>) ", String::from_utf8_lossy(name), arg.name)
            }
        }
        _ => {
            if is_required {
                format!("<{}> ", arg.name)
            } else {
                format!("({}) ", arg.name)
            }
        }
    }
}

/// An `@example` of a custom command or extern, as the `attr example` record holds it.
#[derive(Clone)]
pub struct CustomExample {
    pub example: String,
    pub description: String,
    /// The `--result`. `--result null` is `Some(Value::Nothing)`; only a missing `--result`
    /// is `None`.
    pub result: Option<Value>,
    /// The flags and parameters the example is about, as `@example --for` names them: the help
    /// shown where one of them is typed is this example. Empty when it doesn't say, and then what
    /// it is about is read from its code.
    pub about: Vec<String>,
}

impl FromValue for CustomExample {
    fn from_value(v: Value) -> Result<Self, ShellError> {
        let span = v.span();
        let mut record = v.into_record()?;
        let mut required = |name: &str| {
            record
                .remove(name)
                .ok_or_else(|| ShellError::CantFindColumn {
                    col_name: name.to_string(),
                    span,
                    src_span: span,
                })
                .and_then(String::from_value)
        };
        let example = required("example")?;
        let description = required("description")?;
        Ok(CustomExample {
            example,
            description,
            // A derived `Option` field would turn `--result null` into `None`.
            result: record.remove("result"),
            about: (record.remove("for").map(Vec::from_value).transpose()?).unwrap_or_default(),
        })
    }
}

impl CustomExample {
    pub fn to_example(&self) -> Example<'_> {
        Example {
            example: self.example.as_str(),
            description: self.description.as_str(),
            result: self.result.clone(),
        }
    }
}

#[derive(Clone)]
struct BlockCommand {
    signature: Signature,
    block_id: BlockId,
    attributes: Vec<(String, Value)>,
    examples: Vec<CustomExample>,
    refresh: Option<RefreshPolicy>,
}

impl Command for BlockCommand {
    fn name(&self) -> &str {
        &self.signature.name
    }

    fn signature(&self) -> Signature {
        self.signature.clone()
    }

    fn description(&self) -> &str {
        &self.signature.description
    }

    fn extra_description(&self) -> &str {
        &self.signature.extra_description
    }

    fn run(
        &self,
        _engine_state: &EngineState,
        _stack: &mut Stack,
        _call: &Call,
        _input: PipelineData,
    ) -> Result<crate::PipelineData, crate::ShellError> {
        Err(ShellError::Generic(GenericError::new_internal(
            "Internal error: can't run custom command with 'run', use block_id",
            "",
        )))
    }

    fn command_type(&self) -> CommandType {
        CommandType::Custom
    }

    fn block_id(&self) -> Option<BlockId> {
        Some(self.block_id)
    }

    fn refresh_policy(&self) -> Option<&RefreshPolicy> {
        self.refresh.as_ref()
    }

    fn attributes(&self) -> Vec<(String, Value)> {
        self.attributes.clone()
    }

    fn custom_examples(&self) -> &[CustomExample] {
        &self.examples
    }

    fn search_terms(&self) -> Vec<&str> {
        self.signature
            .search_terms
            .iter()
            .map(String::as_str)
            .collect()
    }

    fn deprecation_info(&self) -> Vec<DeprecationEntry> {
        self.attributes
            .iter()
            .filter_map(|(key, value)| {
                (key == "deprecated")
                    .then_some(value.clone())
                    .map(DeprecationEntry::from_value)
                    .and_then(Result::ok)
            })
            .collect()
    }
}
