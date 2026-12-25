//! The declarative completion router built directly over `nu-protocol` [`ExternDecl`]s.
//!
//! One [`Router`] constructs a route tree per family head and produces:
//! - a structured [`Answer`] used for live completions and `debug complete`;
//! - a syntax-only [`CallHelp`] used for status-line signature help (never running providers).

mod answer;
mod describe;
mod route;
mod said;
mod site;

pub(crate) use said::{Script, Use};
pub use site::{At, Bound, Given, Said, Site};

pub(crate) use crate::script::{unescape_double_quoted, unquoted_attached_range};
pub(crate) use answer::{push_grouped_offer, push_offer};
pub(crate) use describe::{body_expectations, body_range, placeholder_due, terminated};
pub(crate) use route::{Route, RouteReading, Routed, again_calls, call_cwd, route};

use crate::{
    call_view::{FormPart, list_words, shape_and_completion},
    earley::Reader,
    scan::{Event, Kind},
    script::{Dialect, InScript, Quoting, Word},
    table::Table,
    values::BoundVal,
};
use nu_protocol::{
    BuiltinCompletion, BuiltinTable, Completion, DeclId, Delegation, ExternDecl, OptionalValue,
    RouteAlias, RuleKind, Signature, SyntaxShape, TableRef, TableSource, TypeAliasId, Value,
};
use std::{borrow::Cow, collections::BTreeSet, fmt, ops::Range, sync::Arc};

/// The most options a typed name may mean for their values to be offered with it.
pub(crate) const MAX_JOINED_OPTIONS: usize = 3;
pub(crate) const MAX_DEPTH: usize = 8;

/// Normalized `Delegation::Command` parameters extracted from a [`SyntaxShape`].
#[derive(Debug, Clone)]
pub(crate) struct CmdDelegation {
    pub(crate) until: Vec<String>,
    pub(crate) placeholder: Option<String>,
    pub(crate) repeat: bool,
}

impl CmdDelegation {
    /// Whether the words are command lines one after another, as `tmux a ; b` has them: of the
    /// program's own commands, where it declares some.
    pub(crate) fn is_several(&self) -> bool {
        self.repeat && !self.until.is_empty()
    }
}

/// Normalized word-stream tail delegation extracted from a [`SyntaxShape`].
#[derive(Debug, Clone)]
pub(crate) enum TailDelegation {
    Command(CmdDelegation),
    Script {
        remote_dest: Option<String>,
    },
    /// A word that Nushell reads as a script, as `nu -c` has it do.
    Nushell,
    ArgvWords(String),
}

/// Normalized scalar/leaf completion and syntax domain extracted from a [`SyntaxShape`].
#[derive(Debug, Clone)]
pub(crate) enum LeafDomain<'a> {
    Words(Vec<String>),
    Bool,
    Int,
    Any,
    Paths {
        dirs: bool,
    },
    System {
        table: BuiltinTable,
        from_table: bool,
    },
    Table(&'a TableSource),
    Command(DeclId),
    Fallback {
        in_hole: bool,
    },
    Delegation,
    Plain,
}

pub(crate) fn split_argv_spec(
    catalog: &dyn Declarations,
    shape: &SyntaxShape,
) -> Option<(String, Option<String>)> {
    match shape_and_completion(catalog, shape).1 {
        Some(Completion::Delegation(Delegation::ArgvOf { command, split })) => {
            Some((command.item.clone(), split.clone()))
        }
        _ => None,
    }
}

/// Classify word-stream tail delegations (`command`, `remote`, `script`, unsplit `argv-of`).
pub(crate) fn tail_delegation(
    catalog: &dyn Declarations,
    shape: &SyntaxShape,
) -> Option<TailDelegation> {
    match shape_and_completion(catalog, shape).1? {
        Completion::Delegation(Delegation::Command {
            until,
            placeholder,
            repeat,
        }) => Some(TailDelegation::Command(CmdDelegation {
            until: until.clone(),
            placeholder: placeholder.clone(),
            repeat: *repeat,
        })),
        Completion::Delegation(Delegation::Remote { destination }) => {
            Some(TailDelegation::Script {
                remote_dest: destination.as_ref().map(|d| d.item.clone()),
            })
        }
        Completion::Delegation(Delegation::Script { shell }) if shell.item == "nu" => {
            Some(TailDelegation::Nushell)
        }
        Completion::Delegation(Delegation::Script { .. }) => {
            Some(TailDelegation::Script { remote_dest: None })
        }
        Completion::Delegation(Delegation::ArgvOf {
            command,
            split: None,
        }) => Some(TailDelegation::ArgvWords(command.item.clone())),
        _ => None,
    }
}

pub(crate) fn command_delegation(
    catalog: &dyn Declarations,
    shape: &SyntaxShape,
) -> Option<CmdDelegation> {
    match tail_delegation(catalog, shape) {
        Some(TailDelegation::Command(cmd)) => Some(cmd),
        _ => None,
    }
}

/// Classify scalar/leaf shapes and attached completions into one shared [`LeafDomain`].
pub(crate) fn leaf_domain<'a>(
    catalog: &'a dyn Declarations,
    shape: &'a SyntaxShape,
) -> LeafDomain<'a> {
    let (base, comp) = shape_and_completion(catalog, shape);
    let Some(comp) = comp else {
        return base_domain(base);
    };
    match comp {
        Completion::List(ws) => LeafDomain::Words(list_words(ws)),
        Completion::Command(id) => LeafDomain::Command(*id),
        Completion::Table(src) => match &src.table {
            TableRef::Builtin(BuiltinTable::Cwd) => LeafDomain::Paths { dirs: true },
            TableRef::Builtin(table) => LeafDomain::System {
                table: *table,
                from_table: true,
            },
            TableRef::Const(_) | TableRef::Provider(_) => LeafDomain::Table(src),
        },
        Completion::Builtin(BuiltinCompletion::Path(arg)) => LeafDomain::Paths {
            dirs: arg.directories(),
        },
        Completion::Builtin(BuiltinCompletion::EnvVar) => LeafDomain::System {
            table: BuiltinTable::Env,
            from_table: false,
        },
        Completion::Builtin(BuiltinCompletion::Process) => LeafDomain::System {
            table: BuiltinTable::Processes,
            from_table: false,
        },
        Completion::Builtin(_) => LeafDomain::Fallback { in_hole: true },
        Completion::Delegation(_) => LeafDomain::Delegation,
    }
}

/// What may be offered for a word of the shape `base`, which names nothing to complete it.
pub(crate) fn base_domain<'a>(base: &SyntaxShape) -> LeafDomain<'a> {
    match base {
        SyntaxShape::Filepath | SyntaxShape::GlobPattern => LeafDomain::Paths { dirs: false },
        SyntaxShape::Directory => LeafDomain::Paths { dirs: true },
        SyntaxShape::Boolean => LeafDomain::Bool,
        SyntaxShape::Int => LeafDomain::Int,
        SyntaxShape::Any => LeafDomain::Any,
        SyntaxShape::ExternalArgument => LeafDomain::Fallback { in_hole: false },
        _ => LeafDomain::Plain,
    }
}

/// Where a command runs: here, or on another machine, named by its destination.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum World {
    #[default]
    Local,
    Named(String),
}

impl fmt::Display for World {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Local => "local",
            Self::Named(n) => n,
        })
    }
}

/// A `type` as it was declared, borrowed from where the declarations are kept.
#[derive(Debug, Clone, Copy)]
pub struct TypeDef<'a> {
    pub name: &'a str,
    /// The doc comment of the `type`; empty when it has none.
    pub description: &'a str,
    /// What the `type` stands for. An alias of a sequence `type` gives that sequence.
    pub shape: &'a SyntaxShape,
}

/// What is declared: the `extern`s and `type`s in scope.
///
/// Looking a declaration up runs nothing. Whatever only reads syntax (the parser checking an
/// `extern --strict` call, the scanner of a call's words, the grammars, the highlighter) takes
/// this, and so cannot run a provider.
pub trait Declarations {
    /// Every `extern` whose route starts with `head`, and the sections keyed to them.
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>>;

    /// The `type` behind `id`.
    fn resolve_type(&self, _id: TypeAliasId) -> Option<TypeDef<'_>> {
        None
    }

    /// The aliases named under `head`, so that a call names by them the commands they stand for.
    fn aliases(&self, _head: &str) -> Vec<RouteAlias> {
        Vec::new()
    }
}

/// The declarations, and what only a running shell knows beside them: the rows its providers
/// give and its system tables.
pub trait Catalog: Declarations {
    /// The rows of a system table in `world`, each with its description.
    fn system(
        &self,
        _table: BuiltinTable,
        _world: &World,
    ) -> Option<Vec<(String, Option<String>)>> {
        None
    }

    /// The commands of `world` that `fits` accepts for `typed`, each with its description.
    fn commands(
        &self,
        _world: &World,
        _typed: &str,
        _fits: &dyn Fn(&str, &str) -> bool,
    ) -> Option<Vec<(String, Option<String>)>> {
        None
    }

    /// The signature of a provider, whose parameters say what it is given.
    fn provider_signature(&self, _decl_id: DeclId) -> Option<Arc<Signature>> {
        None
    }

    /// The rows the provider gives for `params`, where it is `asked`.
    fn provide_table(
        &self,
        _provider: DeclId,
        _params: &[(String, Vec<String>)],
        _asked: &Asked<'_>,
    ) -> Option<Provided> {
        None
    }

    /// The words `word` stands for, by an `@expand` provider (a git alias).
    fn expand(&self, _provider: DeclId, _word: &str) -> Option<Vec<String>> {
        None
    }

    /// The words an `@expand` provider expands, each with its description.
    fn expand_names(&self, _provider: DeclId) -> Vec<(String, Option<String>)> {
        Vec::new()
    }

    /// The rows kept of a provider's last answer in `cwd`, without running it.
    fn kept_table(&self, _decl_id: DeclId, _cwd: Option<&str>) -> Option<Arc<Table>> {
        None
    }
}

pub(crate) fn provider_narrows(catalog: &dyn Catalog, decl_id: DeclId) -> bool {
    catalog.provider_signature(decl_id).is_some_and(|sig| {
        sig.required_positional
            .iter()
            .chain(&sig.optional_positional)
            .any(|p| p.name == "token")
            || sig.named.iter().any(|f| f.long == "token")
    })
}

pub(crate) fn provider_name(catalog: &dyn Catalog, decl_id: DeclId) -> String {
    catalog
        .provider_signature(decl_id)
        .map_or_else(|| format!("decl#{}", decl_id.get()), |s| s.name.clone())
}

/// How fresh a provider's answer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Freshness {
    #[default]
    Fresh,
    Stale,
    Refreshing,
    Live,
}

impl fmt::Display for Freshness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Refreshing => "refreshing",
            Self::Live => "live",
        })
    }
}

/// What a provider answered with.
#[derive(Debug, Clone, PartialEq)]
pub struct Provided {
    /// The rows of the answer, of which a declaration reads a column.
    pub table: Arc<Table>,
    pub freshness: Freshness,
    /// The answer itself, where it is the record of a completer or `null`: one that says for
    /// itself how what it lists is to be offered, or that declines.
    pub envelope: Option<Arc<Value>>,
}

/// What a provider is told of the line, beside the parameters of its own that the line gives.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Asked<'a> {
    /// What is typed of the value that is asked for.
    pub typed: &'a str,
    /// The words of the call up to the cursor, the last being what is typed of the word there.
    pub words: Vec<&'a str>,
    /// The range of the line that an offer replaces.
    pub span: Range<usize>,
    /// The directory the call names as the one it works in.
    pub cwd: Option<&'a str>,
    /// Where the value is in the call, and what the words before it give.
    pub site: Site,
}

impl<'a> Asked<'a> {
    pub fn at(atoms: &[Atom<'a>], hole: usize, range: Range<usize>, typed: &'a str) -> Self {
        let mut words: Vec<&'a str> = atoms[..hole].iter().map(|a| a.text.unwrap_or("")).collect();
        words.push(typed_prefix(
            atoms[hole].text.unwrap_or(""),
            range.start + typed.len(),
        ));
        Self {
            typed,
            words,
            span: sub_range(&atoms[hole], range),
            cwd: None,
            site: Site::default(),
        }
    }
}

/// One word of a call passed to [`Router::answer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Atom<'a> {
    pub text: Option<&'a str>,
    pub spread: bool,
    pub span: Range<usize>,
    pub inner: Option<Range<usize>>,
    pub quoting: Quoting,
    /// The word of a script that this is of, and the byte of what that says at which this is.
    pub script: Option<(&'a InScript, usize)>,
}

impl<'a> Atom<'a> {
    pub fn bare(text: &'a str, span: Range<usize>) -> Self {
        Self {
            text: Some(text),
            spread: false,
            inner: Some(span.clone()),
            span,
            quoting: Quoting::Bare,
            script: None,
        }
    }

    /// The edit of the line after which this says `value` in place of `part`.
    pub(crate) fn edit(&self, part: &Range<usize>, value: &str) -> Option<(Range<usize>, String)> {
        match self.script_part(part) {
            Some((script, part)) => script.edit(&part, value),
            None => self.word()?.edit(Dialect::Nushell, part, value),
        }
    }

    /// Where the line writes `part` of what this says, if it writes this as it says it.
    pub(crate) fn lift(&self, part: Range<usize>) -> Option<Range<usize>> {
        let (text, inner) = (self.text?, self.inner.as_ref()?);
        let part = range_within(text, &part);
        (inner.len() == text.len()).then(|| inner.start + part.start..inner.start + part.end)
    }

    /// The word of a script that this is of, with where `part` of this is in it.
    pub(crate) fn script_part(&self, part: &Range<usize>) -> Option<(&'a InScript, Range<usize>)> {
        self.script
            .map(|(script, from)| (script, from + part.start..from + part.end))
    }

    /// All that this says, as a script that Nushell reads.
    pub(crate) fn as_script(&self) -> Option<InScript> {
        match self.script {
            Some(_) => None,
            None => Some(InScript::line(self.word()?)),
        }
    }

    /// `word`, of the script that this says.
    fn in_script(&self, word: Word<'static>) -> Option<InScript> {
        let Some((script, from)) = self.script else {
            return Some(InScript::line(self.word()?).within(word));
        };
        let shift = |r: Range<usize>| from + r.start..from + r.end;
        Some(script.within(Word {
            written: shift(word.written),
            inner: word.inner.map(shift),
            ..word
        }))
    }

    fn word(&self) -> Option<Word<'a>> {
        Some(Word {
            said: self.text?.into(),
            written: self.span.clone(),
            quoting: self.quoting,
            inner: self.inner.clone(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Part {
    Call,
    Dispatch,
    OptionName,
    Positional,
    Value,
    Capture(String),
    Terminator,
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Call => "call",
            Self::Dispatch => "dispatch",
            Self::OptionName => "option-name",
            Self::Positional => "positional",
            Self::Value => "value",
            Self::Capture(c) => c,
            Self::Terminator => "terminator",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Owner {
    pub key: Vec<String>,
    pub part: Part,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub value: String,
    pub insert: String,
    pub replace: Range<usize>,
    pub description: Option<String>,
    pub kind: Part,
    pub blocked_by: Option<String>,
    pub group_title: Option<String>,
    pub short_of_long: bool,
    pub pre_filtered: bool,
    pub raw_custom: bool,
    pub(crate) fallback_literal: bool,
}

impl Offer {
    pub(crate) fn new(
        value: String,
        insert: String,
        replace: Range<usize>,
        description: Option<String>,
        kind: Part,
    ) -> Self {
        Self {
            value,
            insert,
            replace,
            description,
            kind,
            blocked_by: None,
            group_title: None,
            short_of_long: false,
            pre_filtered: false,
            raw_custom: false,
            fallback_literal: false,
        }
    }

    /// Apply this offer's replacement span and insertion text to `text` when on UTF-8 boundaries.
    pub fn splice_into(&self, text: &str) -> String {
        let mut edited = text.to_owned();
        if self.replace.start <= self.replace.end
            && self.replace.end <= edited.len()
            && edited.is_char_boundary(self.replace.start)
            && edited.is_char_boundary(self.replace.end)
        {
            edited.replace_range(self.replace.clone(), &self.insert);
        }
        edited
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    Blocked {
        candidate: String,
        rule: RuleKind,
        other: String,
        label: Option<String>,
    },
    AlreadyGiven(String),
    MissingObligation(RuleKind, Vec<String>),
    Spent {
        candidate: String,
    },
    Reading {
        index: usize,
        of: usize,
    },
    Opened(String),
    Joined {
        source: String,
        column: String,
        filters: Vec<(String, String)>,
        rows: usize,
    },
}

impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blocked {
                candidate,
                rule,
                other,
                label,
            } => {
                write!(
                    f,
                    "blocked `{candidate}` by {} with `{other}`",
                    label.as_deref().unwrap_or_else(|| rule.name())
                )
            }
            Self::AlreadyGiven(opt) => write!(f, "already given `{opt}`"),
            Self::MissingObligation(rule, group) => write!(
                f,
                "missing {} obligation: {}",
                rule.name(),
                group.join(", ")
            ),
            Self::Spent { candidate } => write!(f, "spent `{candidate}`"),
            Self::Reading { index, of } => write!(f, "reading {index} of {of}"),
            Self::Opened(section) => write!(f, "section `{section}` is open"),
            Self::Joined {
                source,
                column,
                filters,
                rows,
            } => {
                let fs: Vec<String> = filters.iter().map(|(k, v)| format!("{k}={v}")).collect();
                write!(f, "{source}.{column} where {} ({rows} rows)", fs.join(", "))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Witness {
    pub relation: String,
    pub status: String,
}

/// The files a word may name, which the shell lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    /// Whether directories alone are named.
    pub dirs: bool,
    /// The part of the line that the name of a file replaces.
    pub replace: Range<usize>,
    /// The directory the call names to run in, which the files are those of.
    pub cwd: Option<String>,
    /// The part of a word of a script that they are named in, where they are named in one.
    pub script: Option<(InScript, Range<usize>)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Deferred {
    Paths(Files),
    Fallback,
    /// The answer of `provider` is offered as it says itself: see [`Provided::envelope`].
    Custom {
        provider: DeclId,
        answer: Arc<Value>,
        freshness: Freshness,
        /// What the word may name where the answer declines, which leaves the word to the
        /// shape its parameter is declared with.
        otherwise: Option<Files>,
    },
    CommandLine {
        from_atom: usize,
        byte_start: usize,
        /// The word of a script that is asked for, where the command line is one of a script,
        /// and where the line writes it.
        script: Option<(InScript, Range<usize>)>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Offered,
    Text,
    Deferred(Deferred),
    Empty(&'static str),
    Opaque(String),
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offered => f.write_str("offered"),
            Self::Text => f.write_str("text"),
            Self::Empty(why) => write!(f, "empty({why})"),
            Self::Opaque(why) => write!(f, "opaque({why})"),
            Self::Deferred(Deferred::Paths(Files { dirs: true, .. })) => {
                f.write_str("deferred(dir)")
            }
            Self::Deferred(Deferred::Paths(Files { dirs: false, .. })) => {
                f.write_str("deferred(path)")
            }
            Self::Deferred(Deferred::Fallback) => f.write_str("deferred(fallback)"),
            Self::Deferred(Deferred::Custom { .. }) => f.write_str("deferred(custom)"),
            Self::Deferred(Deferred::CommandLine { from_atom, .. }) => {
                write!(f, "deferred(command-line@{from_atom})")
            }
        }
    }
}

/// The order that what is offered is listed in, from the least its source says of it to the most.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Order {
    /// Best first; ties, and everything while nothing is typed, by name.
    #[default]
    Ranked,
    /// Best first; ties, and everything while nothing is typed, as given: for a list with an
    /// order of its own (units, months, operators).
    RankedThenGiven,
    /// As given.
    Given,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub owner: Owner,
    pub replace: Option<Range<usize>>,
    pub witness: Option<Witness>,
    pub notes: Vec<Note>,
    pub offers: Vec<Offer>,
    pub verdict: Verdict,
    pub group_title: Option<String>,
    pub loading: bool,
    pub delegated: bool,
    pub order: Order,
}

impl Section {
    pub(crate) fn new(
        key: Vec<String>,
        part: Part,
        replace: Option<Range<usize>>,
        verdict: Verdict,
    ) -> Self {
        Self {
            owner: Owner { key, part },
            replace,
            witness: None,
            notes: Vec::new(),
            offers: Vec::new(),
            verdict,
            group_title: None,
            loading: false,
            delegated: false,
            order: Order::default(),
        }
    }

    pub(crate) fn opaque(key: Vec<String>, part: Part, reason: &str) -> Self {
        Self::new(key, part, None, Verdict::Opaque(reason.into()))
    }

    pub(crate) fn finish_offers(&mut self) {
        if self.offers.is_empty() {
            self.verdict = Verdict::Empty("no-match");
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Answer {
    pub sections: Vec<Section>,
}

impl Answer {
    pub fn offers(&self) -> impl Iterator<Item = (&Owner, &Offer)> {
        self.sections
            .iter()
            .flat_map(|s| s.offers.iter().map(move |o| (&s.owner, o)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotSummary {
    pub name: String,
    pub shape: String,
    pub optional: bool,
    pub rest: bool,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveSlot {
    FlagValue {
        spelling: String,
        shape: String,
        description: Option<String>,
        /// How the value may be left out.
        optional: Option<OptionalValue>,
    },
    Positional(SlotSummary),
    /// A word with a grammar of its own, or a tail of words: what may come next at the cursor,
    /// and, for a word, how it is written and the parts of that form the cursor may be in.
    Sequence {
        slot_name: String,
        /// The label of the slot's type, as a summary where `expected` is too long to show.
        shape: String,
        expected: Vec<String>,
        form: Vec<FormPart>,
        /// The parts of `form` that may come next (see [`FormPart::part`]).
        active: Vec<u32>,
        description: Option<String>,
    },
    Body {
        slot_name: String,
        expected: Vec<String>,
        description: Option<String>,
    },
    Subcommand {
        choices: Vec<String>,
    },
    OptionName,
    Delegated,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingHelp {
    pub active: ActiveSlot,
    pub remaining: Vec<SlotSummary>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallHelp {
    pub route: Vec<String>,
    pub readings: Vec<ReadingHelp>,
    /// The first word that no reading has a place for.
    pub stray: Option<Stray>,
}

/// A word that the declarations have no place for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stray {
    pub word: String,
    /// Where the line has it.
    pub written: Range<usize>,
    /// Whether it is written as an option.
    pub option: bool,
    /// The words that are known to go there, one of which may be meant.
    pub known: Vec<String>,
}

/// The declarations alone as a [`Catalog`] that knows nothing a shell would have to run: what
/// status-line help and highlighting route with, so that they never invoke a provider.
#[derive(Clone, Copy)]
pub struct SyntaxOnlyCatalog<'c>(pub &'c dyn Declarations);

impl Declarations for SyntaxOnlyCatalog<'_> {
    fn family(&self, head: &str) -> Vec<Arc<ExternDecl>> {
        self.0.family(head)
    }
    fn resolve_type(&self, id: TypeAliasId) -> Option<TypeDef<'_>> {
        self.0.resolve_type(id)
    }
    fn aliases(&self, head: &str) -> Vec<RouteAlias> {
        self.0.aliases(head)
    }
}

impl Catalog for SyntaxOnlyCatalog<'_> {}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Inherited<'a> {
    pub(crate) cwd: Option<&'a str>,
    pub(crate) values: &'a [BoundVal],
}

/// Parameters for answering a delegated command slice (with optional `--until` / `--placeholder`).
pub(crate) struct CommandBody<'a> {
    pub(crate) key: Vec<String>,
    pub(crate) part: Part,
    pub(crate) atoms: &'a [Atom<'a>],
    pub(crate) words: &'a [Option<&'a str>],
    pub(crate) start: usize,
    pub(crate) hole: usize,
    pub(crate) hole_range: Range<usize>,
    pub(crate) typed_in_hole: usize,
    pub(crate) until: &'a [String],
    pub(crate) placeholder: Option<&'a str>,
    pub(crate) subword_head: bool,
    pub(crate) fits: &'a dyn Fn(&str, &str) -> bool,
    /// The directory the call that hands the command line on names.
    pub(crate) cwd: Option<&'a str>,
    pub(crate) depth: usize,
}

impl<'a> CommandBody<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn simple(
        key: Vec<String>,
        part: Part,
        atoms: &'a [Atom<'a>],
        words: &'a [Option<&'a str>],
        start: usize,
        hole: usize,
        typed_in_hole: usize,
        fits: &'a dyn Fn(&str, &str) -> bool,
        depth: usize,
    ) -> Self {
        Self {
            key,
            part,
            atoms,
            words,
            start,
            hole,
            hole_range: 0..words[hole].map_or(0, str::len),
            typed_in_hole,
            until: &[],
            placeholder: None,
            subword_head: false,
            fits,
            cwd: None,
            depth,
        }
    }
}

pub struct Router<'a> {
    pub catalog: &'a dyn Catalog,
    pub world: &'a World,
}

/// One answer as it is made: every call and script the words hand on is read by the same
/// [`Reader`], so the answer as a whole takes no more than [`Reader::ANSWER`].
pub(crate) struct Answering<'a> {
    pub(crate) reader: &'a Reader<'a>,
    pub(crate) world: &'a World,
}

impl Router<'_> {
    pub fn answer(
        &self,
        atoms: &[Atom<'_>],
        hole: usize,
        typed_in_hole: usize,
        fits: &dyn Fn(&str, &str) -> bool,
    ) -> Answer {
        let answering = Answering {
            reader: &Reader::new(self.catalog, Reader::ANSWER),
            world: self.world,
        };
        let mut sections = Vec::new();
        answering.route_call(atoms, 0, hole, typed_in_hole, fits, None, 0, &mut sections);
        let has_primary = sections.iter().any(|sec| {
            sec.delegated
                || matches!(sec.verdict, Verdict::Deferred(_))
                || sec
                    .offers
                    .iter()
                    .any(|o| !o.fallback_literal && o.blocked_by.is_none())
        });
        if has_primary {
            sections
                .iter_mut()
                .for_each(|sec| sec.offers.retain(|o| !o.fallback_literal));
            sections
                .retain(|sec| !sec.offers.is_empty() || !matches!(sec.verdict, Verdict::Offered));
        }
        Answer { sections }
    }

    pub fn describe_at(
        &self,
        atoms: &[Atom<'_>],
        hole: usize,
        typed_in_hole: usize,
    ) -> Option<CallHelp> {
        let catalog = SyntaxOnlyCatalog(self.catalog);
        let reader = Reader::new(&catalog, Reader::ANSWER);
        describe::describe_call(&reader, atoms, 0, hole, typed_in_hole, 0)
    }
}

impl Answering<'_> {
    /// Unified handler for delegated command tails, option bodies (`-exec ... ;`), and sequence
    /// command holes (`--until` / `--placeholder`).
    pub(crate) fn answer_command_body(&self, b: CommandBody<'_>, sections: &mut Vec<Section>) {
        let atom = &b.atoms[b.hole];
        let hole_slice = b.words[b.hole]
            .and_then(|w| w.get(b.hole_range.clone()))
            .unwrap_or("");
        let typed = typed_prefix(hole_slice, b.typed_in_hole);
        let replace = if b.subword_head {
            sub_range(atom, b.hole_range.clone())
        } else {
            atom.span.clone()
        };
        if b.hole <= b.start {
            let mut sec = Section::new(b.key, b.part, Some(replace.clone()), Verdict::Offered);
            let is_path =
                typed.starts_with(['.', '~', '/']) || typed.contains(std::path::is_separator);
            if let Some(cmds) = (!is_path)
                .then(|| self.reader.catalog.commands(self.world, typed, b.fits))
                .flatten()
            {
                sec.delegated = true;
                let mut seen = BTreeSet::new();
                for (name, desc) in cmds {
                    if (b.fits)(typed, &name) && seen.insert(name.clone()) {
                        push_offer(&mut sec, atom, &b.hole_range, &name, desc, Part::Dispatch);
                    }
                }
                sec.finish_offers();
            } else {
                let byte_start = if b.subword_head && b.start == b.hole {
                    replace.start
                } else {
                    b.atoms[b.start].span.start
                };
                sec.verdict = Verdict::Deferred(Deferred::CommandLine {
                    from_atom: b.start,
                    byte_start,
                    script: None,
                });
            }
            return sections.push(sec);
        }

        let before = sections.len();
        self.route_call(
            b.atoms,
            b.start,
            b.hole,
            b.typed_in_hole,
            b.fits,
            b.cwd,
            b.depth + 1,
            sections,
        );
        let body_words = &b.words[b.start..b.hole];
        let ph_due = typed.is_empty() && placeholder_due(b.until, b.placeholder, body_words);
        if ph_due {
            let answered = sections.split_off(before);
            sections.extend(answered.into_iter().filter(|sec| {
                !matches!(sec.verdict, Verdict::Deferred(Deferred::CommandLine { .. }))
            }));
        } else if sections.len() == before {
            let defer = Deferred::CommandLine {
                from_atom: b.start,
                byte_start: b.atoms[b.start].span.start,
                script: None,
            };
            sections.push(Section::new(
                b.key.clone(),
                b.part,
                Some(replace),
                Verdict::Deferred(defer),
            ));
        }
        if b.until.is_empty() && b.placeholder.is_none() {
            return;
        }
        let range = sub_range(atom, b.hole_range.clone());
        let mut ends = Section::new(b.key, Part::Terminator, Some(range), Verdict::Offered);
        for (word, is_ph) in body_expectations(b.until, b.placeholder, body_words) {
            if (ph_due && !is_ph) || !(b.fits)(typed, &word) {
                continue;
            }
            let part = if is_ph { Part::Value } else { Part::Terminator };
            let desc = (is_ph && word == "{}").then(|| "matched path placeholder".to_owned());
            push_offer(&mut ends, atom, &b.hole_range, &word, desc, part);
        }
        if !ends.offers.is_empty() {
            sections.push(ends);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn answer_script(
        &self,
        key: Vec<String>,
        target_world: &World,
        atoms: &[Atom<'_>],
        start: usize,
        hole: usize,
        typed_in_hole: usize,
        fits: &dyn Fn(&str, &str) -> bool,
        depth: usize,
        sections: &mut Vec<Section>,
    ) {
        let mut script = Script::of(&atoms[start..]);
        let mut push =
            |verdict| sections.push(Section::new(key.clone(), Part::Positional, None, verdict));
        let Some(under) = script.under(hole - start, typed_in_hole) else {
            return push(Verdict::Opaque("no-word-of-a-command".into()));
        };
        let Some((holding, within)) = script.written(under.token) else {
            return push(Verdict::Opaque("word-of-many".into()));
        };
        let in_script = |word: &Atom<'_>| {
            let part = 0..word.text.map_or(0, str::len);
            (within.clone(), part)
        };
        let (argv, at) = match script.used(under.token) {
            Some(Use::Of { argv, at }) => (argv, at),
            Some(Use::File) if *target_world == World::Local => {
                let word = script.call(&[under.token]).remove(0);
                return push(Verdict::Deferred(Deferred::Paths(Files {
                    dirs: false,
                    replace: word.span.clone(),
                    cwd: None,
                    script: Some(in_script(&word)),
                })));
            }
            Some(Use::File) => return push(Verdict::Opaque("remote-path".into())),
            None => return push(Verdict::Opaque("no-word-of-a-command".into())),
        };
        let mut call = script.call(&argv);
        let word = &mut call[at];
        word.script = Some((&within, 0));
        // The word is written anew, and all that says it with it, where it isn't as it says.
        if word.inner.is_none() {
            word.span = holding.span.clone();
        }
        let words: Vec<Option<&str>> = call.iter().map(|atom| atom.text).collect();
        let before = sections.len();
        Answering {
            reader: self.reader,
            world: target_world,
        }
        .answer_command_body(
            CommandBody::simple(
                key,
                Part::Positional,
                &call,
                &words,
                0,
                at,
                under.typed,
                fits,
                depth,
            ),
            sections,
        );
        // A command line of the script is one of the atom that says it.
        for section in &mut sections[before..] {
            let Verdict::Deferred(Deferred::CommandLine {
                from_atom, script, ..
            }) = &mut section.verdict
            else {
                continue;
            };
            *from_atom = start;
            match call[at].inner.clone() {
                Some(written) if call[0].inner.is_some() => {
                    script.get_or_insert_with(|| (within.clone(), written));
                }
                _ => section.verdict = Verdict::Opaque("not-as-written".into()),
            }
        }
    }
}

/// Where the line writes `part` of what `atom` says, or all of it where it can't be told.
pub(crate) fn sub_range(atom: &Atom<'_>, part: Range<usize>) -> Range<usize> {
    atom.lift(part).unwrap_or_else(|| atom.span.clone())
}

/// `range` of `word`, moved back to the boundaries of the characters it cuts.
pub(crate) fn range_within(word: &str, range: &Range<usize>) -> Range<usize> {
    let within = |at: usize| word.floor_char_boundary(at.min(word.len()));
    let start = within(range.start);
    start..within(range.end).max(start)
}

pub(crate) fn typed_prefix(word: &str, at: usize) -> &str {
    &word[..word.floor_char_boundary(at.min(word.len()))]
}

pub(crate) fn attached_slice(word: &str, sub: Range<usize>) -> Option<&str> {
    word.get(unquoted_attached_range(word, sub).0)
}

/// What the word of a non-glued [`Event`] gives, as the program gets it: an option's value
/// attached to its name unquoted, and else the word. With it, the byte of the word's text the
/// value is written at, where it is written there as it says.
pub(crate) fn event_value<'a>(
    atoms: &[Atom<'a>],
    ev: &Event,
) -> Option<(Cow<'a, str>, Option<usize>)> {
    let atom = &atoms[ev.atom];
    let word = atom.text?;
    let (range, quoting) = match ev.kind {
        Kind::Attached { .. } if atom.quoting == Quoting::Bare => {
            unquoted_attached_range(word, ev.sub.clone())
        }
        Kind::Attached { .. } => (ev.sub.clone(), None),
        _ => (0..word.len(), None),
    };
    let slice = word.get(range.clone())?;
    Some(match quoting {
        Some((Quoting::Double, _, _)) if slice.contains('\\') => {
            (unescape_double_quoted(slice), None)
        }
        _ => (Cow::Borrowed(slice), Some(range.start)),
    })
}

/// The text of [`event_value`].
pub(crate) fn event_value_text<'a>(atoms: &[Atom<'a>], ev: &Event) -> Option<Cow<'a, str>> {
    event_value(atoms, ev).map(|(text, _)| text)
}

/// Prepend `command`'s whitespace-separated words before `rest`.
pub(crate) fn argv_of_atoms<'a>(command: &'a str, rest: &[Atom<'a>]) -> (Vec<Atom<'a>>, usize) {
    let mut synthetic: Vec<Atom<'a>> = command
        .split_whitespace()
        .map(|w| Atom::bare(w, 0..0))
        .collect();
    let prefix = synthetic.len();
    synthetic.extend(rest.iter().cloned());
    (synthetic, prefix)
}

pub(crate) type SubwordArgv<'a> = (Vec<Atom<'a>>, Vec<Range<usize>>, Option<(usize, usize)>);

/// Split a sub-word `argv-of` / `list<EXTERN>` slice by `split`, returning synthetic call atoms,
/// separator spans in line coordinates, and `(hole_atom_idx, typed_in_hole)` when `cursor_at` is set.
pub(crate) fn split_subword_argv<'a>(
    command: &'a str,
    atom: &Atom<'a>,
    range: Range<usize>,
    split: &str,
    cursor_at: Option<usize>,
    preserve_quoting: bool,
) -> Option<SubwordArgv<'a>> {
    let full = atom.text?;
    let Range {
        start: r_start,
        end: r_end,
    } = range_within(full, &range);
    let word = &full[r_start..r_end];
    let cursor = cursor_at.map(|at| word.floor_char_boundary(at.clamp(r_start, r_end) - r_start));
    let mk_atom = |text: &'a str, at: usize, span: Range<usize>, inner: Option<Range<usize>>| {
        if preserve_quoting {
            Atom {
                text: Some(text),
                spread: false,
                span,
                inner,
                quoting: atom.quoting,
                script: atom.script.map(|(script, from)| (script, from + at)),
            }
        } else {
            Atom::bare(text, span)
        }
    };
    let head_span = if preserve_quoting {
        atom.span.start..atom.span.start
    } else {
        0..0
    };
    let mut atoms: Vec<Atom<'a>> = command
        .split_whitespace()
        .map(|w| mk_atom(w, 0, head_span.clone(), None))
        .collect();
    if atoms.is_empty() {
        return None;
    }
    let aligned = atom
        .inner
        .as_ref()
        .is_some_and(|inn| inn.len() == full.len());
    let (mut start, mut hole_info, mut separators) = (0usize, None, Vec::new());
    for piece in word.split(split) {
        let piece_end = start + piece.len();
        let piece_range = r_start + start..r_start + piece_end;
        if let Some(cur) = cursor.filter(|&c| hole_info.is_none() && start <= c && c <= piece_end) {
            hole_info = Some((atoms.len(), cur - start));
        }
        let span = sub_range(atom, piece_range);
        atoms.push(mk_atom(
            piece,
            r_start + start,
            span.clone(),
            aligned.then_some(span),
        ));
        if piece_end < word.len() {
            let sep_range = r_start + piece_end..r_start + piece_end + split.len();
            separators.push(sub_range(atom, sep_range));
        }
        start = piece_end + split.len();
    }
    Some((atoms, separators, hole_info))
}
