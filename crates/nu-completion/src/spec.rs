//! Declarative completion specifications (`export complete`, `@complete`, and generated packs).
//!
//! ```text
//! export complete [tar] [
//!   --file(-f): path                 # Archive file
//!   --create(-c)                     # Create a new archive
//!   --extract(-x)                    # Extract from archive
//!   --list(-t)                       # List contents
//!   --gzip(-z)                       # Filter through gzip
//!   ...files: path
//! ] where {
//!   exactly-one [--create --extract --list]
//!   at-most-one [--gzip --bzip2 --xz --zstd]
//! }
//! ```

use crate::{
    grammar::Grammar,
    pack::Generated,
    scan::{self, PORTABLE, Profile},
};
use std::{collections::BTreeSet, fmt, ops::Range, sync::Arc};

pub const MAX_SOURCE: usize = 65_536;
pub const MAX_INPUTS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Code {
    Syntax,
    Grammar,
    Import,
    Binding,
    Duplicate,
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Syntax => "CPL001",
            Self::Grammar => "CPL002",
            Self::Import => "CPL003",
            Self::Binding => "CPL004",
            Self::Duplicate => "CPL005",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: Code,
    pub at: Range<usize>,
    pub message: String,
}

impl Diagnostic {
    pub fn new(code: Code, at: Range<usize>, message: impl Into<String>) -> Self {
        Self {
            code,
            at,
            message: message.into(),
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Diagnostic {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlotKind {
    Option,
    Required,
    Optional,
    Rest,
    Field,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Arity {
    Switch,
    Value,
    OptionalAttached,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub name: String,
    pub short: Option<String>,
    pub kind: SlotKind,
    pub arity: Arity,
    pub description: Option<String>,
    pub once: bool,
    /// True if this slot rebases subsequent `path`/`dir` completions (e.g. `-C: dir cwd`).
    pub cwd: bool,
}

impl Slot {
    pub fn option(name: impl Into<String>, short: Option<String>, takes_value: bool) -> Self {
        Self {
            name: name.into(),
            short,
            kind: SlotKind::Option,
            arity: if takes_value {
                Arity::Value
            } else {
                Arity::Switch
            },
            description: None,
            once: false,
            cwd: false,
        }
    }

    pub fn valued(name: impl Into<String>, kind: SlotKind) -> Self {
        Self {
            name: name.into(),
            short: None,
            kind,
            arity: Arity::Value,
            description: None,
            once: false,
            cwd: false,
        }
    }

    pub fn takes_value(&self) -> bool {
        self.arity != Arity::Switch
    }
}

/// Static candidate word with optional inline description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordItem {
    pub value: String,
    pub description: Option<String>,
}

impl WordItem {
    pub fn plain(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            description: None,
        }
    }
}

/// Relation lookup keyed by other slots in the same call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lookup {
    pub relation: String,
    pub inputs: Vec<(String, usize)>,
    pub within: Option<(Arc<Grammar>, String)>,
}

/// Dynamic Nushell provider command (`by cmd-name [key: slot ...]`) evaluated in the local world.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    pub command: String,
    pub inputs: Vec<(String, usize)>,
    pub within: Option<(Arc<Grammar>, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminator {
    pub word: String,
    pub after: Option<String>,
}

impl Terminator {
    pub fn ends(&self, word: &str, body: &[Option<&str>]) -> bool {
        word == self.word && self.may_follow(body)
    }

    pub fn may_follow(&self, body: &[Option<&str>]) -> bool {
        let Some(after) = &self.after else {
            return !body.is_empty();
        };
        body.len() > 1 && body.last() == Some(&Some(after.as_str()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mount {
    From(String),
    By(String),
    System(String),
    Keyed {
        relation: String,
        by: String,
        next: bool,
    },
    Table {
        rows: Vec<(String, Vec<String>)>,
        by: String,
        fold: bool,
        next: bool,
    },
    Meet(Vec<Mount>),
    Declares(String),
    Consumes(String),
    Available(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Domain {
    Words(Vec<WordItem>),
    Text,
    Path,
    Dir,
    /// Host-provided system domain (`users`, `groups`, `processes`, `pids`, `signals`, `env`, `env-assign`, `hosts`).
    System(String),
    Fallback,
    Lookup(Lookup),
    Provider(Provider),
    Grammar {
        grammar: Arc<Grammar>,
        mounts: Vec<(String, Mount)>,
    },
    /// Remaining words (or words up to `until` terminators) form a nested command line.
    Command {
        until: Vec<Terminator>,
    },
    /// Remaining words form a POSIX shell simple command in the world named by `world`.
    Script {
        world: Option<usize>,
        with: Vec<usize>,
    },
}

impl fmt::Display for Mount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let next = |n: bool| if n { "next " } else { "" };
        match self {
            Self::From(rel) => write!(f, "from {rel}"),
            Self::By(cmd) => write!(f, "by {cmd}"),
            Self::System(kind) => f.write_str(kind),
            Self::Keyed {
                relation,
                by,
                next: n,
            } => write!(f, "keyed {relation} by {}{by}", next(*n)),
            Self::Table {
                rows,
                by,
                fold,
                next: n,
            } => {
                f.write_str(if *fold { "keyed fold {" } else { "keyed {" })?;
                for (k, vs) in rows {
                    write!(f, " {k}: [{}]", vs.join(" "))?;
                }
                write!(f, " }} by {}{by}", next(*n))
            }
            Self::Meet(ms) => {
                f.write_str("meet")?;
                ms.iter().try_for_each(|m| write!(f, " ({m})"))
            }
            Self::Declares(l) => write!(f, "declares {l}"),
            Self::Consumes(l) => write!(f, "consumes {l}"),
            Self::Available(l) => write!(f, "available {l}"),
        }
    }
}

impl fmt::Display for Domain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Words(ws) => {
                let names: Vec<&str> = ws.iter().map(|w| w.value.as_str()).collect();
                write!(f, "words [{}]", names.join(" "))
            }
            Self::Text => f.write_str("text"),
            Self::Path => f.write_str("path"),
            Self::Dir => f.write_str("dir"),
            Self::System(kind) => f.write_str(kind),
            Self::Fallback => f.write_str("fallback"),
            Self::Lookup(l) => write!(f, "from {}", l.relation),
            Self::Provider(p) => write!(f, "by {}", p.command),
            Self::Grammar { grammar, mounts } if mounts.is_empty() => f.write_str(grammar.name()),
            Self::Grammar { grammar, mounts } => {
                write!(f, "{} with {{", grammar.name())?;
                for (c, m) in mounts {
                    write!(f, " {c}: {m}")?;
                }
                f.write_str(" }")
            }
            Self::Command { until } if until.is_empty() => f.write_str("command"),
            Self::Command { until } => {
                f.write_str("command until [")?;
                for (i, t) in until.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    write!(f, "{:?}", t.word)?;
                    if let Some(a) = &t.after {
                        write!(f, " after {a:?}")?;
                    }
                }
                f.write_str("]")
            }
            Self::Script { .. } => f.write_str("script"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RuleKind {
    AtMostOne,
    ExactlyOne,
    Excludes,
    Overrides,
    Requires,
    Terminal,
}

impl RuleKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::AtMostOne => "at-most-one",
            Self::ExactlyOne => "exactly-one",
            Self::Excludes => "excludes",
            Self::Overrides => "overrides",
            Self::Requires => "requires",
            Self::Terminal => "terminal",
        }
    }

    fn from_name(s: &str) -> Option<Self> {
        match s {
            "at-most-one" => Some(Self::AtMostOne),
            "exactly-one" => Some(Self::ExactlyOne),
            "excludes" => Some(Self::Excludes),
            "overrides" => Some(Self::Overrides),
            "requires" => Some(Self::Requires),
            "terminal" => Some(Self::Terminal),
            _ => None,
        }
    }
}

impl fmt::Display for RuleKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub kind: RuleKind,
    pub group: Vec<usize>,
}

pub type Grammars<'a> = &'a dyn Fn(&str) -> Option<Arc<Grammar>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    route: Vec<String>,
    slots: Vec<Slot>,
    domains: Vec<Option<Domain>>,
    rules: Vec<Rule>,
    profile: &'static Profile,
}

impl Spec {
    pub fn of_signature(route: Vec<String>, slots: Vec<Slot>) -> Self {
        Self {
            route,
            domains: vec![None; slots.len()],
            slots,
            rules: Vec::new(),
            profile: &PORTABLE,
        }
    }

    pub fn parse(source: &str, grammars: Grammars<'_>) -> Result<Self, Diagnostic> {
        let mut p = Parser::new(source, grammars)?;
        let (route, prof) = p.head()?;
        let mut spec = Self::of_signature(route, Vec::new());
        spec.profile = prof;
        p.body(&mut spec, false)?;
        Ok(spec)
    }

    pub fn attach(&self, source: &str, grammars: Grammars<'_>) -> Result<Self, Diagnostic> {
        let mut p = Parser::new(source, grammars)?;
        let _ = p.keyword("@complete");
        let mut spec = self.clone();
        p.body(&mut spec, true)?;
        Ok(spec)
    }

    pub fn pack_source(source: &str) -> Result<Option<(String, Range<usize>)>, Diagnostic> {
        let none = |_: &str| None;
        let mut p = Parser::new(source, &none)?;
        p.head()?;
        if !p.keyword("from") {
            return Ok(None);
        }
        let at = p.here();
        let path = p.text("catalog path")?;
        if path.is_empty()
            || path.starts_with(['/', '\\', '~'])
            || path.contains(':')
            || path.split(['/', '\\']).any(|part| part == "..")
        {
            return Err(Diagnostic::new(
                Code::Import,
                at,
                format!("{path}: catalog path must be relative inside its module directory"),
            ));
        }
        Ok(Some((path, at)))
    }

    pub fn parse_pack(
        source: &str,
        grammars: Grammars<'_>,
        generated: &Generated,
    ) -> Result<Vec<Self>, Diagnostic> {
        let mut p = Parser::new(source, grammars)?;
        let (route, prof) = p.head()?;
        p.expect("from")?;
        p.text("catalog path")?;
        let mut specs: Vec<Self> = generated
            .routes
            .iter()
            .map(|r| {
                let words = route.iter().chain(&r.path).cloned().collect();
                let mut spec =
                    Self::of_signature(words, r.slots.iter().map(|(s, _)| s.clone()).collect());
                spec.profile = prof;
                spec.domains = r.slots.iter().map(|(_, d)| d.clone()).collect();
                spec
            })
            .collect();
        let mut patched = BTreeSet::new();
        if p.keyword("with") {
            p.expect("{")?;
            while !p.punct('}') {
                let start = p.here().start;
                let key = p.list(|p| p.text("key word"))?;
                let at = start..p.behind();
                p.expect(":")?;
                let dom = p.domain()?;
                let Some((slot_name, path)) = key.split_last() else {
                    return Err(Diagnostic::new(Code::Syntax, at, "empty patch key"));
                };
                let Some(idx) = generated.routes.iter().position(|r| r.path == path) else {
                    return Err(Diagnostic::new(
                        Code::Import,
                        at,
                        format!("unknown route `{}` in catalog", path.join(" ")),
                    ));
                };
                let Some(slot) = specs[idx].slot(slot_name) else {
                    return Err(Diagnostic::new(
                        Code::Import,
                        at,
                        format!(
                            "route `{}` has no slot `{slot_name}`",
                            specs[idx].route.join(" ")
                        ),
                    ));
                };
                if !specs[idx].slots[slot].takes_value() {
                    return Err(Diagnostic::new(
                        Code::Binding,
                        at,
                        format!("`{slot_name}` is a switch and cannot take a domain"),
                    ));
                }
                if !patched.insert((idx, slot)) {
                    return Err(Diagnostic::new(
                        Code::Binding,
                        at,
                        format!("duplicate patch for `{}`", key.join(" ")),
                    ));
                }
                let resolved = resolve_domain(&specs[idx], dom, at)?;
                specs[idx].domains[slot] = Some(resolved);
            }
        }
        if p.peek().is_some() {
            return Err(Diagnostic::new(
                Code::Syntax,
                p.here(),
                "unexpected trailing tokens",
            ));
        }
        Ok(specs)
    }

    pub fn bind(&mut self, slot: usize, domain: Domain) {
        if let Some(d) = self.domains.get_mut(slot) {
            *d = Some(domain);
        }
    }

    pub fn profile(&self) -> &'static Profile {
        self.profile
    }

    pub fn set_profile(&mut self, profile: &'static Profile) {
        self.profile = profile;
    }

    pub fn route(&self) -> &[String] {
        &self.route
    }

    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    pub fn domain(&self, slot: usize) -> Option<&Domain> {
        self.domains.get(slot)?.as_ref()
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    pub fn slot(&self, name: &str) -> Option<usize> {
        self.slots.iter().position(|s| s.name == name)
    }

    pub fn option(&self, spelling: &str) -> Option<usize> {
        self.slots.iter().position(|s| {
            s.kind == SlotKind::Option
                && (s.name == spelling || s.short.as_deref() == Some(spelling))
        })
    }

    pub fn positionals(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.slots.len()).filter(|&i| {
            matches!(
                self.slots[i].kind,
                SlotKind::Required | SlotKind::Optional | SlotKind::Rest
            )
        })
    }

    pub fn key(&self, slot: usize) -> Vec<String> {
        self.route
            .iter()
            .cloned()
            .chain(self.slots.get(slot).map(|s| s.name.clone()))
            .collect()
    }

    pub fn names(&self, group: &[usize]) -> Vec<&str> {
        group
            .iter()
            .filter_map(|&s| self.slots.get(s).map(|sl| sl.name.as_str()))
            .collect()
    }
}

// --- Lexer & Parser ---

pub(crate) fn unescape_string(s: &str) -> Option<(String, usize)> {
    let quote = s.chars().next()?;
    if !matches!(quote, '"' | '\'') {
        return None;
    }
    let mut out = String::new();
    let mut chars = s.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        if c == quote {
            return Some((out, i + c.len_utf8()));
        }
        if quote == '"' && c == '\\' {
            let (_, esc) = chars.next()?;
            out.push(match esc {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                '\\' => '\\',
                '"' => '"',
                other => other,
            });
        } else {
            out.push(c);
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok<'a> {
    Word(&'a str),
    Str(String),
    Punct(char),
    Rest,
}

type LookupInputs<'a> = Vec<(&'a str, &'a str, Range<usize>)>;

enum WrittenDom<'a> {
    Ready(Domain),
    Lookup {
        relation: &'a str,
        inputs: LookupInputs<'a>,
        within: Option<(Arc<Grammar>, String)>,
    },
    Provider {
        command: String,
        inputs: LookupInputs<'a>,
        within: Option<(Arc<Grammar>, String)>,
    },
    Script {
        world: Option<(&'a str, Range<usize>)>,
        with: Vec<(&'a str, Range<usize>)>,
    },
}

struct Parser<'a> {
    tokens: Vec<(Tok<'a>, Range<usize>)>,
    comments: Vec<(usize, &'a str)>,
    at: usize,
    end: usize,
    grammars: Grammars<'a>,
}

fn is_option(w: &str) -> bool {
    let name = w.strip_prefix("--").or_else(|| w.strip_prefix('-'));
    name.is_some_and(|n| {
        !n.is_empty()
            && n.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    })
}

fn is_short(w: &str) -> bool {
    let mut cs = w.chars();
    matches!((cs.next(), cs.next(), cs.next()), (Some('-'), Some(c), None) if c.is_ascii_alphanumeric())
}

impl<'a> Parser<'a> {
    fn new(source: &'a str, grammars: Grammars<'a>) -> Result<Self, Diagnostic> {
        if source.len() > MAX_SOURCE {
            return Err(Diagnostic::new(
                Code::Syntax,
                0..0,
                format!("declaration exceeds {MAX_SOURCE} bytes"),
            ));
        }
        let (mut tokens, mut comments) = (Vec::new(), Vec::new());
        let (mut i, mut spaced) = (0, true);
        while i < source.len() {
            let rest = &source[i..];
            let c = rest.chars().next().unwrap_or(' ');
            if c.is_whitespace() {
                spaced = true;
                i += c.len_utf8();
                continue;
            }
            let len = if c == '#' && spaced {
                let len = rest.find('\n').unwrap_or(rest.len());
                comments.push((i, rest[1..len].trim()));
                len
            } else if "[]{}():?,".contains(c) {
                if c != ',' {
                    tokens.push((Tok::Punct(c), i..i + 1));
                }
                1
            } else if matches!(c, '"' | '\'') {
                let (s, len) = unescape_string(rest).ok_or_else(|| {
                    Diagnostic::new(Code::Syntax, i..i + 1, "unterminated string")
                })?;
                tokens.push((Tok::Str(s), i..i + len));
                len
            } else if rest.starts_with("...") {
                tokens.push((Tok::Rest, i..i + 3));
                3
            } else {
                let len = rest
                    .find(|ch: char| ch.is_whitespace() || "[]{}():?,\"'".contains(ch))
                    .unwrap_or(rest.len());
                tokens.push((Tok::Word(&rest[..len]), i..i + len));
                len
            };
            spaced = false;
            i += len;
        }
        Ok(Self {
            tokens,
            comments,
            at: 0,
            end: source.len(),
            grammars,
        })
    }

    fn peek(&self) -> Option<&Tok<'a>> {
        self.tokens.get(self.at).map(|(t, _)| t)
    }

    fn here(&self) -> Range<usize> {
        self.tokens
            .get(self.at)
            .map_or(self.end..self.end, |(_, r)| r.clone())
    }

    fn behind(&self) -> usize {
        self.at
            .checked_sub(1)
            .and_then(|i| self.tokens.get(i))
            .map_or(0, |(_, r)| r.end)
    }

    fn punct(&mut self, c: char) -> bool {
        let hit = self.peek() == Some(&Tok::Punct(c));
        self.at += usize::from(hit);
        hit
    }

    fn keyword(&mut self, w: &str) -> bool {
        let hit = self.peek() == Some(&Tok::Word(w));
        self.at += usize::from(hit);
        hit
    }

    fn expect(&mut self, exp: &str) -> Result<(), Diagnostic> {
        let mut cs = exp.chars();
        let ok = match (cs.next(), cs.next()) {
            (Some(c), None) if "[]{}():?".contains(c) => self.punct(c),
            _ => self.keyword(exp),
        };
        ok.then_some(())
            .ok_or_else(|| Diagnostic::new(Code::Syntax, self.here(), format!("expected `{exp}`")))
    }

    fn word(&mut self, what: &str) -> Result<&'a str, Diagnostic> {
        match self.tokens.get(self.at) {
            Some((Tok::Word(w), _)) => {
                self.at += 1;
                Ok(w)
            }
            _ => Err(Diagnostic::new(
                Code::Syntax,
                self.here(),
                format!("expected {what}"),
            )),
        }
    }

    fn text(&mut self, what: &str) -> Result<String, Diagnostic> {
        match self.tokens.get(self.at) {
            Some((Tok::Word(w), _)) => {
                self.at += 1;
                Ok((*w).to_owned())
            }
            Some((Tok::Str(s), _)) => {
                self.at += 1;
                Ok(s.clone())
            }
            _ => Err(Diagnostic::new(
                Code::Syntax,
                self.here(),
                format!("expected {what}"),
            )),
        }
    }

    fn list<T>(
        &mut self,
        mut item: impl FnMut(&mut Self) -> Result<T, Diagnostic>,
    ) -> Result<Vec<T>, Diagnostic> {
        self.expect("[")?;
        let mut out = Vec::new();
        while !self.punct(']') {
            if self.peek().is_none() {
                return Err(Diagnostic::new(Code::Syntax, self.here(), "unclosed `[`"));
            }
            out.push(item(self)?);
        }
        Ok(out)
    }

    fn head(&mut self) -> Result<(Vec<String>, &'static Profile), Diagnostic> {
        self.keyword("export");
        self.expect("complete")?;
        let route = self.list(|p| p.text("command word"))?;
        if route.is_empty() {
            return Err(Diagnostic::new(
                Code::Syntax,
                self.here(),
                "route cannot be empty",
            ));
        }
        let prof = if self.keyword("profile") {
            let at = self.here();
            let name = self.word("profile name")?;
            scan::profile(name).ok_or_else(|| {
                Diagnostic::new(Code::Binding, at, format!("unknown profile `{name}`"))
            })?
        } else {
            &PORTABLE
        };
        Ok((route, prof))
    }

    fn body(&mut self, spec: &mut Spec, attached: bool) -> Result<(), Diagnostic> {
        let mut pending: Vec<(usize, WrittenDom<'a>, Range<usize>)> = Vec::new();
        let mut slot_spans: Vec<(usize, usize)> = Vec::new();
        if self.punct('[') {
            while !self.punct(']') {
                if self.peek().is_none() {
                    return Err(Diagnostic::new(Code::Syntax, self.here(), "unclosed `[`"));
                }
                let start = self.here().start;
                if attached {
                    let at = self.here();
                    let name = self.word("slot name")?;
                    let slot = spec.slot(name).ok_or_else(|| {
                        Diagnostic::new(Code::Binding, at, format!("unknown slot `{name}`"))
                    })?;
                    self.expect(":")?;
                    let dom_at = self.here();
                    let dom = self.domain()?;
                    pending.push((slot, dom, dom_at));
                    continue;
                }
                let rest = if self.peek() == Some(&Tok::Rest) {
                    self.at += 1;
                    true
                } else {
                    false
                };
                let at = self.here();
                let name = self.word("slot name")?;
                if spec.slot(name).is_some() {
                    return Err(Diagnostic::new(
                        Code::Duplicate,
                        at,
                        format!("duplicate slot `{name}`"),
                    ));
                }
                let slot = if !rest && is_option(name) {
                    let short = if self.punct('(') {
                        let sat = self.here();
                        let s = self.word("short option")?;
                        if !is_short(s) {
                            return Err(Diagnostic::new(
                                Code::Syntax,
                                sat,
                                format!("invalid short option `{s}`"),
                            ));
                        }
                        self.expect(")")?;
                        Some(s.to_owned())
                    } else {
                        None
                    };
                    let mut sl = Slot::option(name, short, false);
                    if self.punct('?') {
                        sl.arity = Arity::OptionalAttached;
                    }
                    sl
                } else {
                    let kind = if rest {
                        SlotKind::Rest
                    } else if self.punct('?') {
                        SlotKind::Optional
                    } else {
                        SlotKind::Required
                    };
                    Slot::valued(name, kind)
                };
                let idx = spec.slots.len();
                spec.slots.push(slot);
                spec.domains.push(None);
                if self.punct(':') {
                    if spec.slots[idx].kind == SlotKind::Option
                        && spec.slots[idx].arity == Arity::Switch
                    {
                        spec.slots[idx].arity = Arity::Value;
                    }
                    let dom_at = self.here();
                    let dom = self.domain()?;
                    if self.keyword("cwd") {
                        spec.slots[idx].cwd = true;
                    }
                    pending.push((idx, dom, dom_at));
                }
                slot_spans.push((idx, start));
            }
        }
        // Attach trailing `# comment` descriptions on the same line as each slot.
        for (i, &(slot_idx, start)) in slot_spans.iter().enumerate() {
            let next_start = slot_spans.get(i + 1).map_or(self.end, |&(_, s)| s);
            if let Some(&(_, desc)) = self
                .comments
                .iter()
                .find(|&&(at, _)| at > start && at < next_start)
                && !desc.is_empty()
            {
                spec.slots[slot_idx].description = Some(desc.to_owned());
            }
        }
        for (slot, dom, at) in pending {
            let resolved = resolve_domain(spec, dom, at)?;
            spec.domains[slot] = Some(resolved);
        }
        if self.keyword("where") {
            self.expect("{")?;
            while !self.punct('}') {
                if self.peek().is_none() {
                    return Err(Diagnostic::new(
                        Code::Syntax,
                        self.here(),
                        "unclosed `where {`",
                    ));
                }
                let at = self.here();
                let kw = self.word("rule name")?;
                let kind = RuleKind::from_name(kw).ok_or_else(|| {
                    Diagnostic::new(Code::Syntax, at.clone(), format!("unknown rule `{kw}`"))
                })?;
                let names: Vec<String> = match kind {
                    RuleKind::AtMostOne | RuleKind::ExactlyOne | RuleKind::Overrides => {
                        self.list(|p| p.text("option name"))?
                    }
                    RuleKind::Excludes | RuleKind::Requires => {
                        vec![self.text("first option")?, self.text("second option")?]
                    }
                    RuleKind::Terminal => {
                        if self.peek() == Some(&Tok::Punct('[')) {
                            self.list(|p| p.text("option name"))?
                        } else {
                            vec![self.text("option name")?]
                        }
                    }
                };
                let mut group = Vec::with_capacity(names.len());
                for name in &names {
                    let id = spec.option(name).ok_or_else(|| {
                        Diagnostic::new(
                            Code::Binding,
                            at.clone(),
                            format!("rule `{kw}` references unknown option `{name}`"),
                        )
                    })?;
                    group.push(id);
                }
                spec.rules.push(Rule { kind, group });
            }
        }
        if self.peek().is_some() {
            return Err(Diagnostic::new(
                Code::Syntax,
                self.here(),
                "unexpected trailing tokens",
            ));
        }
        Ok(())
    }

    fn domain(&mut self) -> Result<WrittenDom<'a>, Diagnostic> {
        let at = self.here();
        let head = self.word("domain")?;
        match head {
            "text" => Ok(WrittenDom::Ready(Domain::Text)),
            "path" => Ok(WrittenDom::Ready(Domain::Path)),
            "dir" | "directory" => Ok(WrittenDom::Ready(Domain::Dir)),
            "users" | "groups" | "processes" | "pids" | "signals" | "env" | "env-assign"
            | "hosts" => Ok(WrittenDom::Ready(Domain::System(head.to_owned()))),
            "fallback" => Ok(WrittenDom::Ready(Domain::Fallback)),
            "words" => {
                let items = self.list(|p| {
                    let value = p.text("word")?;
                    let description = if p.punct(':') {
                        Some(p.text("description")?)
                    } else {
                        None
                    };
                    Ok(WordItem { value, description })
                })?;
                Ok(WrittenDom::Ready(Domain::Words(items)))
            }
            "command" => {
                let until = if self.keyword("until") {
                    self.list(|p| {
                        let word = p.text("terminator word")?;
                        let after = if p.keyword("after") {
                            Some(p.text("preceding word")?)
                        } else {
                            None
                        };
                        Ok(Terminator { word, after })
                    })?
                } else {
                    Vec::new()
                };
                Ok(WrittenDom::Ready(Domain::Command { until }))
            }
            "script" => {
                let world = if self.keyword("at") {
                    let sat = self.here();
                    Some((self.word("world slot")?, sat))
                } else {
                    None
                };
                let with = if self.keyword("with") {
                    self.list(|p| {
                        let sat = p.here();
                        Ok((p.word("context slot")?, sat))
                    })?
                } else {
                    Vec::new()
                };
                Ok(WrittenDom::Script { world, with })
            }
            "from" => {
                let relation = self.word("relation name")?;
                let inputs = self.lookup_inputs()?;
                let within = self.within_clause()?;
                Ok(WrittenDom::Lookup {
                    relation,
                    inputs,
                    within,
                })
            }
            "by" => {
                let command = self.text("provider command")?;
                let inputs = self.lookup_inputs()?;
                let within = self.within_clause()?;
                Ok(WrittenDom::Provider {
                    command,
                    inputs,
                    within,
                })
            }
            grammar_name => {
                let grammar = (self.grammars)(grammar_name).ok_or_else(|| {
                    Diagnostic::new(
                        Code::Binding,
                        at,
                        format!("unknown domain or grammar `{grammar_name}`"),
                    )
                })?;
                let mut mounts = Vec::new();
                if self.keyword("with") {
                    self.expect("{")?;
                    while !self.punct('}') {
                        let cap_at = self.here();
                        let cap = self.word("capture name")?.to_owned();
                        if !grammar.capture_names().iter().any(|c| c == &cap) {
                            return Err(Diagnostic::new(
                                Code::Binding,
                                cap_at,
                                format!("grammar `{grammar_name}` has no capture `{cap}`"),
                            ));
                        }
                        self.expect(":")?;
                        let mount = self.mount()?;
                        mounts.push((cap, mount));
                    }
                }
                Ok(WrittenDom::Ready(Domain::Grammar { grammar, mounts }))
            }
        }
    }

    fn lookup_inputs(&mut self) -> Result<LookupInputs<'a>, Diagnostic> {
        if self.peek() != Some(&Tok::Punct('[')) {
            return Ok(Vec::new());
        }
        let inputs = self.list(|p| {
            let key = p.word("input key")?;
            p.expect(":")?;
            let at = p.here();
            let slot = p.word("slot name")?;
            Ok((key, slot, at))
        })?;
        if inputs.len() > MAX_INPUTS {
            return Err(Diagnostic::new(
                Code::Binding,
                self.here(),
                format!("at most {MAX_INPUTS} lookup inputs allowed"),
            ));
        }
        Ok(inputs)
    }

    fn within_clause(&mut self) -> Result<Option<(Arc<Grammar>, String)>, Diagnostic> {
        if !self.keyword("within") {
            return Ok(None);
        }
        let at = self.here();
        let gname = self.word("grammar name")?;
        let grammar = (self.grammars)(gname).ok_or_else(|| {
            Diagnostic::new(Code::Binding, at, format!("unknown grammar `{gname}`"))
        })?;
        self.expect("at")?;
        let cap_at = self.here();
        let cap = self.word("capture name")?.to_owned();
        if !grammar.capture_names().iter().any(|c| c == &cap) {
            return Err(Diagnostic::new(
                Code::Binding,
                cap_at,
                format!("grammar `{gname}` has no capture `{cap}`"),
            ));
        }
        Ok(Some((grammar, cap)))
    }

    fn mount(&mut self) -> Result<Mount, Diagnostic> {
        let at = self.here();
        let kind = self.word("mount")?;
        match kind {
            "from" => Ok(Mount::From(self.word("relation")?.to_owned())),
            "by" => Ok(Mount::By(self.text("command")?)),
            "users" | "groups" | "processes" | "pids" | "signals" | "env" | "env-assign"
            | "hosts" => Ok(Mount::System(kind.to_owned())),
            "declares" => Ok(Mount::Declares(self.word("ledger")?.to_owned())),
            "consumes" => Ok(Mount::Consumes(self.word("ledger")?.to_owned())),
            "available" => Ok(Mount::Available(self.word("ledger")?.to_owned())),
            "meet" => {
                let mut parts = Vec::new();
                while self.punct('(') {
                    parts.push(self.mount()?);
                    self.expect(")")?;
                }
                if parts.len() < 2 {
                    return Err(Diagnostic::new(
                        Code::Syntax,
                        at,
                        "`meet` requires at least two parenthesized mounts",
                    ));
                }
                Ok(Mount::Meet(parts))
            }
            "keyed" => {
                let fold = self.keyword("fold");
                if self.punct('{') {
                    let mut rows = Vec::new();
                    while !self.punct('}') {
                        let k = self.text("table key")?;
                        self.expect(":")?;
                        let vals = self.list(|p| p.text("value"))?;
                        rows.push((k, vals));
                    }
                    self.expect("by")?;
                    let next = self.keyword("next");
                    let by = self.word("key capture")?.to_owned();
                    Ok(Mount::Table {
                        rows,
                        by,
                        fold,
                        next,
                    })
                } else {
                    let relation = self.word("relation")?.to_owned();
                    self.expect("by")?;
                    let next = self.keyword("next");
                    let by = self.word("key capture")?.to_owned();
                    Ok(Mount::Keyed { relation, by, next })
                }
            }
            other => Err(Diagnostic::new(
                Code::Syntax,
                at,
                format!("unknown mount `{other}`"),
            )),
        }
    }
}

fn resolve_inputs(
    spec: &Spec,
    inputs: Vec<(&str, &str, Range<usize>)>,
) -> Result<Vec<(String, usize)>, Diagnostic> {
    inputs
        .into_iter()
        .map(|(k, slot_name, at)| {
            let idx = spec.slot(slot_name).ok_or_else(|| {
                Diagnostic::new(Code::Binding, at, format!("unknown slot `{slot_name}`"))
            })?;
            Ok((k.to_owned(), idx))
        })
        .collect()
}

fn resolve_domain(
    spec: &Spec,
    dom: WrittenDom<'_>,
    _at: Range<usize>,
) -> Result<Domain, Diagnostic> {
    match dom {
        WrittenDom::Ready(d) => Ok(d),
        WrittenDom::Lookup {
            relation,
            inputs,
            within,
        } => Ok(Domain::Lookup(Lookup {
            relation: relation.to_owned(),
            inputs: resolve_inputs(spec, inputs)?,
            within,
        })),
        WrittenDom::Provider {
            command,
            inputs,
            within,
        } => Ok(Domain::Provider(Provider {
            command,
            inputs: resolve_inputs(spec, inputs)?,
            within,
        })),
        WrittenDom::Script { world, with } => {
            let world = match world {
                Some((name, at)) => Some(spec.slot(name).ok_or_else(|| {
                    Diagnostic::new(Code::Binding, at, format!("unknown slot `{name}`"))
                })?),
                None => None,
            };
            let with = with
                .into_iter()
                .map(|(name, at)| {
                    spec.slot(name).ok_or_else(|| {
                        Diagnostic::new(Code::Binding, at, format!("unknown slot `{name}`"))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Domain::Script { world, with })
        }
    }
}
